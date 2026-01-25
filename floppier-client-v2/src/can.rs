use embassy_rp::spinlock_mutex::SpinlockRawMutex;
use embassy_sync::channel::Channel;
use floppier_proto::ControlMessageKind;
use heapless::Vec;
use mcp2518fd::id::StandardId;

use crate::CanResources;

pub struct FifoFull;

static CAN_MESSAGE_QUEUE: Channel<SpinlockRawMutex<1>, CanMessage, 16> = Channel::new();

struct CanMessage {
    id: StandardId,
    data: Option<Vec<u8, 8>>,
}

pub fn queue_control_message<const N: usize>(
    kind: ControlMessageKind,
    data: [u8; N],
) -> Result<(), FifoFull> {
    let id = match kind {
        k @ (ControlMessageKind::Fault
        | ControlMessageKind::Pong
        | ControlMessageKind::Ready
        | ControlMessageKind::Status) => {
            StandardId::new(((k as u16) << 4) & get_node_id() as u16).unwrap()
        }
        k => unreachable!("tried to send a S2C message: {k:?}"),
    };

    let mut buf = [0u8; 8];
    buf[..data.len()].copy_from_slice(&data[..]);

    let message = CanMessage {
        id,
        data: Some(Vec::from_slice(&buf).unwrap()),
    };

    CAN_MESSAGE_QUEUE.try_send(message).map_err(|_| FifoFull)
}

fn get_node_id() -> u8 {
    // FIXME: read in node ID from flash

    0
}

#[embassy_executor::task]
pub async fn can_task(r: CanResources) {
    todo!()
}
