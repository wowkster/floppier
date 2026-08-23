#![feature(async_fn_track_caller)]

use std::{
    collections::{BTreeMap, HashMap, hash_map::Entry},
    sync::Arc,
    thread,
    time::Duration,
};

use anyhow::Context;
use clap::Parser as _;
use floppier_proto::{ControlMessageKind, MessageCategory, StatusMessageKind};
use midly::live::SystemRealtime::Continue;
use slcan_fd::{
    Can2Frame, CanFrame, Id, NominalBitRate, OperatingMode, StandardId, tokio::CanSocket,
};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_serial::SerialPortBuilderExt as _;

use tokio_util::task::AbortOnDropHandle;

/// Server program to drive Floppier hardware client
#[derive(Debug, clap::Parser)]
#[command(version, about, long_about = None)]
pub struct Args {
    /// Serial port configuration
    #[arg(short, long, default_value = "/dev/ttyUSB0")]
    pub serial_port: String,

    /// Serial port baud rate
    #[arg(short, long, default_value_t = 115_200)]
    pub baud_rate: u32,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    /* Open a serial connection with the supplied settings */

    let port = args.serial_port;
    let baud_rate = args.baud_rate;

    println!();
    println!("Serial Connection");
    println!("================");
    println!("Port: {}", port);
    println!("Baud Rate: {}", baud_rate);
    println!();

    let mut serial_port = tokio_serial::new(&port, baud_rate)
        .open_native_async()
        .context("failed to open serial port")?;

    serial_port
        .set_exclusive(false)
        .expect("unable to set serial port exclusive to false");

    let mut socket = CanSocket::new(serial_port);

    socket.close().await?;
    socket.set_operating_mode(OperatingMode::Normal).await?;
    socket.open(NominalBitRate::Rate1Mbit).await?;

    let can = Arc::new(CanManager::new(socket));

    /* Check client connection */

    println!("Connecting to client...");

    let id = can_id(
        MessageCategory::Status,
        StatusMessageKind::Presence as u8,
        0,
    );

    if can
        .request_with_timeout(id, Duration::from_millis(100))
        .await
        .is_some()
    {
        println!("CAN device detected. Sending debug frame...");
    } else {
        eprintln!("ERROR: CAN device with ID #0 was not detected");
        std::process::exit(1);
    }

    let can_clone = Arc::clone(&can);
    tokio::spawn(async move {
        loop {
            can_clone
                .send(
                    can_id(
                        MessageCategory::Control,
                        ControlMessageKind::Heartbeat as _,
                        BROADCAST,
                    ),
                    &0u64.to_be_bytes(),
                )
                .await;

            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });

    can.send(
        can_id(
            MessageCategory::Control,
            ControlMessageKind::Reset as _,
            BROADCAST,
        ),
        &[],
    )
    .await;

    tokio::time::sleep(Duration::from_millis(2_000)).await;

    // loop {
    //     for n in 12..127- 12 {
    //         for i in 0..8 {
    //             can.send(can_id(MessageCategory::SetDriveState, i, BROADCAST), &[u8::MAX])
    //                 .await;
    //             tokio::time::sleep(Duration::from_millis(100)).await;
    //             can.send(can_id(MessageCategory::SetDriveState, i, BROADCAST), &[n])
    //                 .await;
    //         }
    //         tokio::time::sleep(Duration::from_millis(1_000)).await;
    //     }
    // }

    loop {
        for n in 12..127 - 48 {
            for i in 0..4 {
                can.send(can_id(MessageCategory::SetDriveState, i, 0), &[n])
                    .await;
                tokio::time::sleep(Duration::from_millis(70)).await;
            }
            for i in 4..8 {
                can.send(can_id(MessageCategory::SetDriveState, i, 0), &[n + 12])
                    .await;
                tokio::time::sleep(Duration::from_millis(70)).await;
            }
            for i in 0..4 {
                can.send(can_id(MessageCategory::SetDriveState, i, 1), &[n + 24])
                    .await;
                tokio::time::sleep(Duration::from_millis(70)).await;
            }
            for i in 4..8 {
                can.send(can_id(MessageCategory::SetDriveState, i, 1), &[n + 24])
                    .await;
                tokio::time::sleep(Duration::from_millis(70)).await;
            }
            for i in (0..8).rev() {
                can.send(
                    can_id(MessageCategory::SetDriveState, i, BROADCAST),
                    &[u8::MAX],
                )
                .await;
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        }
        // tokio::time::sleep(Duration::from_millis(1_000)).await;
    }
}

struct CanManager {
    subscription_tx: mpsc::Sender<(StandardId, oneshot::Sender<broadcast::Receiver<Can2Frame>>)>,
    frame_tx: mpsc::Sender<Can2Frame>,
    _task: AbortOnDropHandle<()>,
}

impl CanManager {
    fn new(mut socket: CanSocket<tokio_serial::SerialStream>) -> Self {
        let (subscription_tx, mut subscription_rx) =
            mpsc::channel::<(StandardId, oneshot::Sender<broadcast::Receiver<Can2Frame>>)>(32);
        let (frame_tx, mut frame_rx) = mpsc::channel::<Can2Frame>(32);

        let task = tokio::spawn(async move {
            let mut subscriptions: HashMap<StandardId, broadcast::Sender<Can2Frame>> =
                HashMap::new();

            loop {
                tokio::select! {
                    m = subscription_rx.recv() => {
                        let Some((id, response)) = m else {
                            // tx has been dropped so we should exit
                            return;
                        };

                        // create a new broadcast channel if needed and send
                        // back a receiver
                        let sender = subscriptions
                            .entry(id)
                            .or_insert_with(|| broadcast::channel(4).0);
                        response.send(sender.subscribe()).ok();
                    }
                    r = socket.read() => {
                        let f = match r {
                            Ok(x) => x,
                            Err(e) => {
                                eprintln!("ERROR: failed to read CAN frame: {e}");
                                return;
                            }
                        };

                        match f {
                            CanFrame::Can2(frame) => {
                                match frame.id() {
                                    Id::Standard(standard_id) => {
                                        // try to send the frame to subscribers
                                        // or remove the subscription if all
                                        // receivers are closed
                                        if let Entry::Occupied(entry) = subscriptions.entry(standard_id)  {
                                            eprintln!("DEBUG: received CAN frame: {frame:?}");

                                            if entry.get().send(frame).is_err() {
                                                entry.remove();
                                            }
                                        } else {
                                            eprintln!("DEBUG: received CAN frame with no subscriber: {frame:?}");
                                        }
                                    }
                                    Id::Extended(_) => {
                                        eprintln!("WARN: received CAN frame with extended ID: {frame:?}");
                                        continue;
                                    }
                                }
                            }
                            CanFrame::CanFd(frame) => {
                                eprintln!("WARN: received CAN FD frame: {frame:?}");
                                continue;
                            },
                        }
                    }
                    m = frame_rx.recv() => {
                        let Some(frame) = m else {
                            // tx has been dropped so we should exit
                            return;
                        };

                        eprintln!("DEBUG: sending CAN frame: {frame:?}");

                        if let Err(e) = socket.send(frame).await {
                            eprintln!("ERROR: failed to send CAN frame: {e}");
                            return;
                        }
                    }
                }
            }
        });

        Self {
            subscription_tx,
            frame_tx,
            _task: AbortOnDropHandle::new(task),
        }
    }

    async fn recv_with_id(&self, id: StandardId) -> Can2Frame {
        // insert subscription into map
        let (tx, rx) = oneshot::channel();
        self.subscription_tx.send((id, tx)).await.unwrap();

        // wait for the task to return us a receiver
        let mut f_rx = rx.await.unwrap();

        // wait for the frame to arrive
        f_rx.recv().await.unwrap()
    }

    async fn send_raw(&self, frame: Can2Frame) {
        // TODO: wait for IO response
        self.frame_tx.send(frame).await.unwrap();
    }

    #[track_caller]
    async fn send(&self, id: StandardId, data: &[u8]) {
        self.frame_tx
            .send(Can2Frame::new_data(id, data).unwrap())
            .await
            .unwrap();
    }

    async fn request(&self, id: StandardId) -> Can2Frame {
        self.send_raw(Can2Frame::new_remote(id, 0).unwrap()).await;
        self.recv_with_id(id).await
    }

    async fn request_with_timeout(&self, id: StandardId, timeout: Duration) -> Option<Can2Frame> {
        tokio::time::timeout(timeout, self.request(id)).await.ok()
    }
}

const BROADCAST: u8 = 0xF;

const fn can_id(category: MessageCategory, kind: u8, device: u8) -> StandardId {
    let mut id = 0u16;

    id |= category as u16 & 0x7;
    id <<= 4;
    id |= kind as u16 & 0xF;
    id <<= 4;
    id |= device as u16 & 0xF;

    StandardId::new(id).unwrap()
}
