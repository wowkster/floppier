use core::sync::atomic::{AtomicBool, Ordering};

use embassy_futures::select::{Either, select};
use embassy_rp::spinlock_mutex::SpinlockRawMutex;
use embassy_sync::channel::{Channel, TrySendError};
use embassy_time::{Duration, Instant, Timer};

use crate::tasks::step::{StepperCommand, queue_stepper_command};

static HEARTBEAT_CHANNEL: Channel<SpinlockRawMutex<2>, u64, 2> = Channel::new();
static HEARTBEAT_DETECTED: AtomicBool = AtomicBool::new(false);

pub fn feed_heartbeat_channel(sequence_number: u64) -> Result<(), u64> {
    HEARTBEAT_CHANNEL
        .try_send(sequence_number)
        .map_err(|TrySendError::Full(e)| e)
}

pub fn heartbeat_detected() -> bool {
    HEARTBEAT_DETECTED.load(Ordering::Relaxed)
}

#[embassy_executor::task]
pub async fn heartbeat_task() {
    const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(500);

    let heartbeat_rx = HEARTBEAT_CHANNEL.receiver();
    let mut deadline = Instant::now() + HEARTBEAT_INTERVAL;

    loop {
        match select(heartbeat_rx.receive(), Timer::at(deadline)).await {
            Either::First(_sequence_number) => {
                // TODO: check sequence number against previously RXed value

                // rxed heartbeat, kick the deadline down the road
                deadline = Instant::now() + HEARTBEAT_INTERVAL;

                HEARTBEAT_DETECTED.store(true, Ordering::Relaxed);
            }
            Either::Second(_) => {
                // timer expired before heartbeat rxed. halt and stop timer.
                queue_stepper_command(StepperCommand::Halt).ok();
                deadline = Instant::MAX;

                HEARTBEAT_DETECTED.store(false, Ordering::Relaxed);
            }
        }
    }
}
