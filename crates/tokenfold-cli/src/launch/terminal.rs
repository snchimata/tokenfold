use std::io::{self, Write};

#[cfg(windows)]
use windows_sys::Win32::System::Console::{
    ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
};

pub(super) struct TerminalState {
    #[cfg(unix)]
    input: rustix::termios::Termios,
    #[cfg(windows)]
    input: u32,
    #[cfg(windows)]
    output: u32,
}

impl TerminalState {
    pub(super) fn capture() -> io::Result<Self> {
        Ok(Self {
            #[cfg(unix)]
            input: rustix::termios::tcgetattr(io::stdin())?,
            #[cfg(windows)]
            input: console_mode(STD_INPUT_HANDLE)?,
            #[cfg(windows)]
            output: console_mode(STD_OUTPUT_HANDLE)?,
        })
    }

    // A force-killed TUI cannot run its own terminal cleanup. Do not touch a normal exit.
    pub(super) fn restore(self) {
        #[cfg(windows)]
        let can_reset = unsafe {
            SetConsoleMode(
                GetStdHandle(STD_OUTPUT_HANDLE),
                self.output | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
            ) != 0
        };
        #[cfg(not(windows))]
        let can_reset = true;
        if can_reset {
            let mut stdout = io::stdout().lock();
            // Stop synchronized output, mouse/focus reporting and paste, then restore the screen.
            let _ = stdout.write_all(
                b"\x1b[?2026l\x1b[?1000;1002;1003;1004;1006;2004l\x1b[?1049l\x1b[r\x1b[0m\x1b[?25h",
            );
            let _ = stdout.flush();
        }
        #[cfg(unix)]
        let _ = rustix::termios::tcsetattr(
            io::stdin(),
            rustix::termios::OptionalActions::Now,
            &self.input,
        );
        #[cfg(windows)]
        unsafe {
            SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), self.input);
            SetConsoleMode(GetStdHandle(STD_OUTPUT_HANDLE), self.output);
        }
    }
}

#[cfg(windows)]
fn console_mode(which: u32) -> io::Result<u32> {
    let mut mode = 0;
    // GetConsoleMode checks the standard handle and writes only to the supplied DWORD.
    if unsafe { GetConsoleMode(GetStdHandle(which), &mut mode) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(mode)
}
