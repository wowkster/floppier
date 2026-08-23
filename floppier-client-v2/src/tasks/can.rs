use embassy_embedded_hal::shared_bus::asynch::spi::SpiDevice;
use embassy_futures::select::{Either, select};
use embassy_rp::{
    gpio::{Input, Level, Output, Pull},
    peripherals::SPI1,
    spi::{Async, Config, Spi},
    spinlock_mutex::SpinlockRawMutex,
};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel, mutex::Mutex};
use embassy_time::{Delay, Timer};
use floppier_proto::{
    ControlMessageKind, MessageCategory, MidiMessageKind, ParallelMode, StandardIdExt,
    StatusMessageKind,
};
use heapless::Vec;
use mcp2518fd::{
    MCP2518FD,
    id::{Id, StandardId},
    memory::controller::{
        configuration::OperationMode,
        diagnostic::{BusDiagnosticRegister1, TransmitReceiveErrorCountRegister},
        fifo::{
            FifoNumber, HIGHEST_FIFO_PRIORITY, PayloadSize, RetransmissionAttempts,
            TxQueueControlRegister, TxQueueStatusRegister,
        },
        filter::FilterNumber,
        interrupt::{
            InterruptFlagCode, InterruptRegister, RxInterruptFlagCode, TxInterruptFlagCode,
        },
    },
    message::{rx::RxMessage, tx::TxMessage},
    settings::{
        BitTimeConfiguration, DataBitTimeConfiguration, FifoConfiguration, FifoMode,
        FilterConfiguration, FilterMatchMode, IoConfiguration, NominalBitTimeConfiguration,
        OscillatorConfiguration, RxFifoConfiguration, Settings, TxQueueConfiguration,
    },
};
use static_cell::StaticCell;

use crate::{
    CanResources, Irqs,
    tasks::{heartbeat, step},
};
use floppier_client_v2::floppy_drive::note::Note;

// ========================= CAN MESSAGE QUEUE =========================

static CAN_MESSAGE_QUEUE: Channel<SpinlockRawMutex<1>, CanMessage, 4> = Channel::new();

struct CanMessage {
    id: StandardId,
    data: Option<Vec<u8, 8>>,
}

impl From<CanMessage> for TxMessage {
    fn from(value: CanMessage) -> Self {
        match value.data {
            Some(data) => Self::new_2_0(value.id, &data).unwrap(),
            None => Self::new_remote(value.id, 0).unwrap(),
        }
    }
}

pub struct FifoFullError;

pub fn queue_status_message(kind: StatusMessageKind, data: &[u8]) -> Result<(), FifoFullError> {
    let mut id = 0u16;

    id |= ((MessageCategory::Status as u16) & 0x7) << 8;
    id |= ((kind as u16) & 0xF) << 4;
    id |= ((get_node_id() as u16) & 0xF) << 0;

    let id = defmt::unwrap!(StandardId::new(id), "failed to construct CAN ID");
    let buf = defmt::unwrap!(Vec::from_slice(&data), "data does not fit into 8 bytes");

    let message = CanMessage {
        id,
        data: Some(buf),
    };

    CAN_MESSAGE_QUEUE
        .try_send(message)
        .map_err(|_| FifoFullError)
}

// ========================================================

const fn get_node_id() -> u8 {
    // FIXME: read in node ID from flash

    const NODE_ID: u8 = const {
        match u8::from_str_radix(env!("CAN_NODE_ID"), 10) {
            Ok(x) => x,
            Err(_) => panic!("failed to parse CAN_NODE_ID"),
        }
    };

    NODE_ID
}

type CanSpi = Spi<'static, Async>;
type CanSpiBus = Mutex<CriticalSectionRawMutex, CanSpi>;
type CanSpiDevice = SpiDevice<'static, CriticalSectionRawMutex, CanSpi, Output<'static>>;

static SPI_BUS: StaticCell<CanSpiBus> = StaticCell::new();

#[embassy_executor::task]
pub async fn can_task(r: CanResources) {
    let spi = Spi::new(r.spi, r.sclk, r.mosi, r.miso, r.tx_dma, r.rx_dma, Irqs, {
        let mut cfg = Config::default();
        cfg.frequency = 10_000_000;
        cfg
    });
    let cs = Output::new(r.cs, Level::High);
    let mut n_int = Input::new(r.n_int, Pull::Up);

    let spi_bus = SPI_BUS.init(Mutex::new(spi));

    let mut can = MCP2518FD::new(SpiDevice::new(spi_bus, cs));

    init_can(&mut can)
        .await
        .expect("failed to configure CAN controller");

    let message_queue_rx = CAN_MESSAGE_QUEUE.receiver();

    // stack ring buffer for storing extra queued messages before sending them
    // over to the CAN controller (extends RAM on the MCP2518FD)
    let mut tx_ring = heapless::Deque::<CanMessage, 16>::new();

    loop {
        match select(n_int.wait_for_low(), message_queue_rx.receive()).await {
            Either::First(_) => {
                let irq = can.get_highest_interrupt_codes().await.unwrap();

                assert_ne!(
                    irq.generic_code(),
                    InterruptFlagCode::NoInterrupt,
                    "interrupt was asserted, but interrupt status register is empty"
                );

                if irq.generic_code() == InterruptFlagCode::NoInterrupt {
                    continue;
                }

                if irq.generic_code() == InterruptFlagCode::InvalidMessageOccurred {
                    defmt::warn!("received invalid message interrupt");

                    can.modify_register(|_reg: BusDiagnosticRegister1| {
                        // clear out the diagnostic flags
                        0.into()
                    })
                    .await
                    .unwrap();

                    can.modify_register(|mut reg: InterruptRegister| {
                        reg.clear_ivmif();
                        reg
                    })
                    .await
                    .unwrap();

                    Timer::after_millis(10).await;

                    continue;
                }

                if irq.generic_code() == InterruptFlagCode::TransmitAttemptInterrupt {
                    defmt::warn!("transmission attempts exhausted. resetting tx queue fifo");

                    can.modify_register(|mut reg: TxQueueStatusRegister| {
                        reg.clear_txatif();
                        reg
                    })
                    .await
                    .unwrap();
                    can.modify_register(|mut reg: TxQueueControlRegister| {
                        reg.set_freset();
                        reg
                    })
                    .await
                    .unwrap();

                    while can.read_register::<TxQueueControlRegister>().await.unwrap().freset() {
                        Timer::after_micros(500).await;
                    }

                    defmt::debug!("finished resetting tx queue fifo");

                    continue;
                }

                if irq.generic_code() == InterruptFlagCode::ErrorInterrupt {
                    let trec = can
                        .read_register::<TransmitReceiveErrorCountRegister>()
                        .await
                        .unwrap();
                    let op_mode = can.get_op_mode().await.unwrap();

                    if trec.txbo() && op_mode != OperationMode::Configuration {
                        defmt::error!("received error interrupt: {:?}", defmt::Debug2Format(&trec));
                    }

                    can.modify_register(|mut reg: InterruptRegister| {
                        reg.clear_cerrif();
                        reg
                    })
                    .await
                    .unwrap();

                    continue;
                }

                if irq.generic_code() == InterruptFlagCode::RxTxMabOverOrUnderflow {
                    panic!("received rx/tx mab over/underflow interrupt")
                }

                match irq.rx_code() {
                    RxInterruptFlagCode::NoInterrupt => {}
                    RxInterruptFlagCode::FifoInterrupt(fifo_number) => {
                        if can
                            .get_rx_overflow_interrupt_statuses()
                            .await
                            .unwrap()
                            .get_interrupt(fifo_number)
                        {
                            // fifo overflowed

                            panic!("rx fifo overflowed")
                        } else {
                            // fifo not empty

                            if let Some(rx_msg) = can
                                .rx_fifo_get_next(fifo_number)
                                .await
                                .expect("failed to read from rx fifo")
                            {
                                handle_rx_message(rx_msg);
                            } else {
                                unreachable!(
                                    "rx fifo interrupt was asserted, but no messages were available to read"
                                );
                            }
                        }

                        continue;
                    }
                    RxInterruptFlagCode::Reserved => unreachable!("unexpected interrupt"),
                }

                match irq.tx_code() {
                    TxInterruptFlagCode::NoInterrupt => {}
                    TxInterruptFlagCode::TxqInterrupt => {
                        // TXQ not full interrupt
                        if let Some(msg) = tx_ring.pop_front() {
                            can.tx_queue_transmit_message(&msg.into()).await.unwrap();
                        } else {
                            // no more queued messages, so disable this not full interrupt
                            can.modify_register(|mut reg: TxQueueControlRegister| {
                                reg.set_txqnie(false);
                                reg
                            })
                            .await
                            .unwrap();
                        }
                        continue;
                    }
                    TxInterruptFlagCode::FifoInterrupt(_) | TxInterruptFlagCode::Reserved => {
                        unreachable!("unexpected interrupt")
                    }
                }

                unreachable!("unexpected interrupt: {:?}", irq.generic_code());
            }
            Either::Second(msg) => {
                if !can.tx_queue_is_full().await.unwrap() {
                    can.tx_queue_transmit_message(&msg.into())
                        .await
                        .unwrap_or_else(|e| {
                            panic!("failed to queue CAN message for transmission (error = {e:?})")
                        });
                } else {
                    tx_ring
                        .push_back(msg)
                        .unwrap_or_else(|_| panic!("tx ring buffer capacity exceeded"));

                    // raise an interrupt once we can tx again
                    can.modify_register(|mut reg: TxQueueControlRegister| {
                        reg.set_txqnie(true);
                        reg
                    })
                    .await
                    .unwrap();
                }
            }
        }
    }
}

fn handle_rx_message(rx_msg: RxMessage) {
    defmt::trace!("rx_msg = {}", rx_msg);

    let Id::Standard(id) = rx_msg.id() else {
        defmt::warn!("rxed message with extended ID");
        return;
    };

    let category = defmt::unwrap!(
        id.message_category(),
        "failed to decode message category from CAN ID"
    );

    match category {
        MessageCategory::Control => {
            if rx_msg.header().rtr() {
                defmt::warn!("rxed control message with RTR bit set");
                return;
            }

            let kind = defmt::unwrap!(
                ControlMessageKind::try_from(id.upper_nibble()),
                "failed to decode control message kind from id"
            );

            handle_control_message(kind, rx_msg.data());
        }
        MessageCategory::Status => {
            if !rx_msg.header().rtr() {
                defmt::warn!("rxed status message without RTR bit set");
                return;
            }

            let kind = defmt::unwrap!(
                StatusMessageKind::try_from(id.upper_nibble()),
                "failed to decode status message kind from id"
            );

            handle_status_rtr_message(kind);
        }
        MessageCategory::SetDriveState => {
            if rx_msg.header().rtr() {
                defmt::warn!("rxed set drive state message with RTR bit set");
                return;
            }

            let drive_index = id.upper_nibble();

            handle_set_drive_state_message(drive_index, rx_msg.data());
        }
        MessageCategory::Midi => {
            let kind = defmt::unwrap!(
                MidiMessageKind::try_from(id.upper_nibble()),
                "failed to decode midi message kind from id"
            );
            let channel = id.lower_nibble();

            handle_midi_message(kind, channel, rx_msg.data());
        }
    }
}

fn handle_control_message(kind: ControlMessageKind, data: &[u8]) {
    match kind {
        ControlMessageKind::Halt => {
            defmt::assert_eq!(data.len(), 0);

            step::queue_stepper_command(step::StepperCommand::Halt).ok();
        }
        ControlMessageKind::Heartbeat => {
            let bytes: [u8; 8] = defmt::unwrap!(data.try_into());
            let sequence_number = u64::from_be_bytes(bytes);

            heartbeat::feed_heartbeat_channel(sequence_number).ok();
        }
        ControlMessageKind::SetDriveAssociations => {
            defmt::assert_eq!(data.len(), 3);

            let drive_mask = data[0];
            let channel_mask = u16::from_be_bytes([data[1], data[2]]);

            step::queue_stepper_command(step::StepperCommand::SetDriveAssociations {
                drive_mask,
                channel_mask,
            })
            .ok();
        }
        ControlMessageKind::SetMovementEnabled => {
            defmt::assert_eq!(data.len(), 1);

            let enabled = data[0] != 0;

            step::queue_stepper_command(step::StepperCommand::SetMovementEnabled(enabled)).ok();
        }
        ControlMessageKind::SetParallelMode => {
            defmt::assert_eq!(data.len(), 1);

            let parallel_mode = defmt::unwrap!(
                ParallelMode::try_from(data[0]),
                "failed to decode ParallelMode from control message data"
            );

            step::queue_stepper_command(step::StepperCommand::SetParallelMode(parallel_mode)).ok();
        }
        ControlMessageKind::Reset => {
            step::queue_stepper_command(step::StepperCommand::ResetDrives).ok();
        }
    }
}

fn handle_status_rtr_message(kind: StatusMessageKind) {
    match kind {
        StatusMessageKind::Presence => {
            queue_status_message(StatusMessageKind::Presence, &[]).ok();
        }
        _ => defmt::unimplemented!(),
    }
}

fn handle_set_drive_state_message(drive_index: u8, data: &[u8]) {
    defmt::assert!(drive_index < 8, "drive index is out of range");

    // If the provided Note value is invalid (i.e. > 127) we interpret that as a
    // command to stop playing the current note
    let note = Note::try_from(data[0]).ok();

    step::queue_stepper_command(step::StepperCommand::SetDriveNotes {
        mask: 1 << drive_index,
        note,
    })
    .ok();
}

/// Decode and interpret standard MIDI messages that have been marshled over CAN
fn handle_midi_message(kind: MidiMessageKind, channel: u8, data: &[u8]) {
    match kind {
        MidiMessageKind::NoteOff => {
            let note = defmt::unwrap!(Note::try_from(data[0]).ok());
            let _velocity = data[1];

            // TODO: technically the MIDI standard allows for notes to be turned
            // off with some velocity but its unclear how this feature should
            // work in this system

            step::queue_stepper_command(step::StepperCommand::SetChannelState {
                channel,
                note,
                velocity: 0,
            })
            .ok();
        }
        MidiMessageKind::NoteOn => {
            let note = defmt::unwrap!(Note::try_from(data[0]).ok());
            let velocity = data[1];

            step::queue_stepper_command(step::StepperCommand::SetChannelState {
                channel,
                note,
                velocity,
            })
            .ok();
        }
        MidiMessageKind::PitchBend => {
            let lsb = data[0] as i32;
            let msb = data[1] as i32;

            step::queue_stepper_command(step::StepperCommand::SetChannelPitchBend {
                channel,
                // magic midi formula (weirdly packed 14-bit signed value)
                // TODO: check to see if this actual works lol
                value: (((msb << 7) | lsb) - 8192) as i16,
            })
            .ok();
        }
    }
}

async fn init_can(can: &mut MCP2518FD<CanSpiDevice>) -> Result<(), mcp2518fd::ConfigError> {
    can.reset().await?;

    can.configure(
        Settings {
            oscillator: OscillatorConfiguration::default(),
            io_configuration: IoConfiguration::new(),
            bit_time_configuration: BitTimeConfiguration::new(
                NominalBitTimeConfiguration::RATE_1_MBIT,
                DataBitTimeConfiguration::RATE_5_MBIT,
            ),
            tx_event_fifo: None,
            tx_queue: Some(
                TxQueueConfiguration::new(HIGHEST_FIFO_PRIORITY, 16, PayloadSize::Bytes8)
                    .with_retransmission_attempts(RetransmissionAttempts::ThreeRetries)
                    .with_transmit_attempts_exhausted_interrupt(true),
            ),
            enable_time_based_counter: false,
            data_bits_to_match: None,
            enable_can_error_interrupts: true,
            enable_spi_error_interrupt: true,
            enable_ecc_error_interrupt: true,
        },
        &mut Delay,
    )
    .await?;

    can.modify_register(|mut ciint: InterruptRegister| {
        ciint.set_txatie(true);
        ciint
    })
    .await?;

    can.configure_fifo(
        FifoNumber::Fifo1,
        FifoConfiguration {
            fifo_size: 20,
            payload_size: PayloadSize::Bytes8,
            mode: FifoMode::Receive(
                RxFifoConfiguration::new()
                    .with_fifo_overflow_interrupt(true)
                    .with_fifo_not_empty_interrupt(true),
            ),
        },
    )
    .await?;

    // rx broadcast control and set drive state messages
    can.configure_filter(
        FilterNumber::Filter0,
        Some(FilterConfiguration {
            buffer_pointer: FifoNumber::Fifo1,
            mode: FilterMatchMode::StandardOnly,
            filter_bits: Id::Standard(StandardId::new(0b000_0000_1111).unwrap()),
            // ignore the message type bits and match against the id bits
            mask_bits: Id::Standard(StandardId::new(0b100_0000_1111).unwrap()),
        }),
    )
    .await?;

    // rx our control and set drive state messages
    can.configure_filter(
        FilterNumber::Filter1,
        Some(FilterConfiguration {
            buffer_pointer: FifoNumber::Fifo1,
            mode: FilterMatchMode::StandardOnly,
            filter_bits: Id::Standard(StandardId::new((get_node_id() as u16) & 0xF).unwrap()),
            // ignore the message type bits and match against the id bits
            mask_bits: Id::Standard(StandardId::new(0b100_0000_1111).unwrap()),
        }),
    )
    .await?;

    // rx midi messages
    can.configure_filter(
        FilterNumber::Filter2,
        Some(FilterConfiguration {
            buffer_pointer: FifoNumber::Fifo1,
            mode: FilterMatchMode::StandardOnly,
            filter_bits: Id::Standard(StandardId::new(0b100_0000_0000).unwrap()),
            // ignore the message type bits and match against the id bits
            mask_bits: Id::Standard(StandardId::new(0b111_0000_0000).unwrap()),
        }),
    )
    .await?;

    can.set_op_mode(OperationMode::NormalCan2, &mut Delay)
        .await?;

    Ok(())
}
