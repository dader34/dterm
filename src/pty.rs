//! Runs a login shell on a pseudo-terminal and moves bytes to and from it.

use std::ffi::{CStr, CString};
use std::io;
use std::os::raw::{c_char, c_int, c_void};

pub enum Read {
    Data(usize),
    Empty,
    Closed,
}

pub struct Pty {
    fd: c_int,
    pub pid: libc::pid_t,
    pending: Vec<u8>,
}

fn winsize(cols: usize, rows: usize) -> libc::winsize {
    libc::winsize { ws_row: rows as u16, ws_col: cols as u16, ws_xpixel: 0, ws_ypixel: 0 }
}

/// Whether a variable marks a process as running inside a Claude Code session.
/// Shells must not inherit these when dterm itself was started from one.
fn from_claude_session(name: &str) -> bool {
    name.starts_with("CLAUDE_CODE_") || matches!(name, "CLAUDECODE" | "CLAUDE_PID" | "CLAUDE_EFFORT" | "AI_AGENT")
}

impl Pty {
    /// Starts the user's shell in `cwd`.
    pub fn spawn(cols: usize, rows: usize, cwd: &str) -> io::Result<Pty> {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
        let name = shell.rsplit('/').next().unwrap_or("zsh");
        let shell_c = CString::new(shell.as_str())?;
        // A leading dash asks for a login shell.
        let arg0 = CString::new(format!("-{name}"))?;
        let cwd_c = CString::new(cwd)?;

        let mut env: Vec<CString> = std::env::vars()
            .filter(|(k, _)| !matches!(k.as_str(), "TERM" | "COLORTERM" | "TERM_PROGRAM"))
            .filter(|(k, _)| !from_claude_session(k))
            .filter_map(|(k, v)| CString::new(format!("{k}={v}")).ok())
            .collect();
        env.push(CString::new("TERM=xterm-256color")?);
        env.push(CString::new("COLORTERM=truecolor")?);
        env.push(CString::new("TERM_PROGRAM=dterm")?);
        if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
            env.push(CString::new("LANG=en_US.UTF-8")?);
        }
        let argv = [arg0.as_ptr(), std::ptr::null()];
        let mut envp: Vec<*const c_char> = env.iter().map(|e| e.as_ptr()).collect();
        envp.push(std::ptr::null());

        let mut ws = winsize(cols, rows);
        let mut fd: c_int = -1;
        // Only async-signal-safe calls are allowed in the child.
        let pid = unsafe { libc::forkpty(&mut fd, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) };
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            unsafe {
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                libc::chdir(cwd_c.as_ptr());
                libc::execve(shell_c.as_ptr(), argv.as_ptr(), envp.as_ptr());
                libc::_exit(127);
            }
        }
        unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        Ok(Pty { fd, pid, pending: Vec::new() })
    }

    /// Takes over a shell started by another copy of dterm.
    pub fn adopt(fd: c_int, pid: libc::pid_t) -> Option<Pty> {
        if unsafe { libc::isatty(fd) } != 1 {
            return None;
        }
        let pty = Pty { fd, pid, pending: Vec::new() };
        pty.pass_on(false);
        Some(pty)
    }

    pub fn fd(&self) -> c_int {
        self.fd
    }

    /// Sets whether a program started by dterm keeps this shell's connection.
    pub fn pass_on(&self, on: bool) {
        unsafe { libc::fcntl(self.fd, libc::F_SETFD, if on { 0 } else { libc::FD_CLOEXEC }) };
    }

    pub fn read(&mut self, buf: &mut [u8]) -> Read {
        let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut c_void, buf.len()) };
        if n > 0 {
            return Read::Data(n as usize);
        }
        if n == 0 {
            return Read::Closed;
        }
        match io::Error::last_os_error().kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Read::Empty,
            _ => Read::Closed,
        }
    }

    pub fn write(&mut self, data: &[u8]) {
        self.pending.extend_from_slice(data);
        self.flush();
    }

    /// Writes as much queued input as the shell will take right now.
    pub fn flush(&mut self) {
        while !self.pending.is_empty() {
            let n = unsafe { libc::write(self.fd, self.pending.as_ptr() as *const c_void, self.pending.len()) };
            if n <= 0 {
                break;
            }
            self.pending.drain(..n as usize);
        }
    }

    pub fn resize(&self, cols: usize, rows: usize) {
        let ws = winsize(cols, rows);
        unsafe { libc::ioctl(self.fd, libc::TIOCSWINSZ, &ws) };
    }

    /// The shell's current directory.
    pub fn cwd(&self) -> Option<String> {
        unsafe {
            let mut info: libc::proc_vnodepathinfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as c_int;
            let got = libc::proc_pidinfo(
                self.pid,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                &mut info as *mut _ as *mut c_void,
                size,
            );
            if got <= 0 {
                return None;
            }
            let path = CStr::from_ptr(info.pvi_cdir.vip_path.as_ptr() as *const c_char);
            Some(path.to_string_lossy().into_owned())
        }
    }

    /// Name of the program in the foreground, if it isn't the shell itself.
    pub fn foreground(&self) -> Option<String> {
        unsafe {
            let group = libc::tcgetpgrp(self.fd);
            if group <= 0 || group == self.pid {
                return None;
            }
            let mut buf = [0u8; 256];
            let n = libc::proc_name(group, buf.as_mut_ptr() as *mut c_void, buf.len() as u32);
            if n <= 0 {
                return None;
            }
            Some(String::from_utf8_lossy(&buf[..n as usize]).into_owned())
        }
    }
}

impl Pty {
    /// When the program in the foreground started, in seconds since 1970.
    /// None while the shell itself is in front.
    pub fn foreground_started(&self) -> Option<u64> {
        unsafe {
            let group = libc::tcgetpgrp(self.fd);
            if group <= 0 || group == self.pid {
                return None;
            }
            let mut info: libc::proc_bsdinfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::proc_bsdinfo>() as c_int;
            let got = libc::proc_pidinfo(group, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut c_void, size);
            if got <= 0 { None } else { Some(info.pbi_start_tvsec) }
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.fd);
            libc::kill(self.pid, libc::SIGHUP);
        }
    }
}

/// Collects shells that have exited.
pub fn reap() {
    unsafe { while libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) > 0 {} }
}
