use anyhow::{Result, bail};
use serialport::SerialPort;

#[macro_export]
macro_rules! pause {
    () => {
        $crate::io::pause_impl(None);
    };
    ($($arg:tt)*) => {
        $crate::io::pause_impl(Some(&format!($($arg)*)));
    };
}

pub fn pause_impl(message: Option<&str>) {
    use std::io::{Write, stdin, stdout};
    use termion::input::TermRead;
    use termion::raw::IntoRawMode;

    println!("{}", message.unwrap_or("Press any key to continue..."));

    let mut stdout = stdout().into_raw_mode().unwrap();
    stdout.flush().unwrap();
    stdin().events().next();
}
