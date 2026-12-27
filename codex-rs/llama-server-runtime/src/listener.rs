use std::net::SocketAddrV4;

use crate::Error;

// Bind readiness to the child's listening socket. A matching
// alias from another process that won the bind race cannot authorize a turn.
#[cfg(target_os = "linux")]
pub(super) fn check(pid: u32, address: SocketAddrV4) -> Result<(), Error> {
    use std::io::BufRead;
    use std::io::BufReader;

    let endpoint = format!("0100007F:{:04X}", address.port());
    let table = std::fs::File::open(format!("/proc/{pid}/net/tcp")).map_err(|_| Error::Busy)?;
    let target = BufReader::new(table)
        .lines()
        .map_while(Result::ok)
        .find_map(|line| {
            // Columns 1, 3 and 9 are local_address, state (0A = LISTEN) and inode.
            let mut fields = line.split_ascii_whitespace();
            if fields.nth(1)? != endpoint || fields.nth(1)? != "0A" {
                return None;
            }
            Some(std::path::PathBuf::from(format!(
                "socket:[{}]",
                fields.nth(5)?
            )))
        })
        .ok_or(Error::Busy)?;
    let mut files = std::fs::read_dir(format!("/proc/{pid}/fd")).map_err(|_| Error::Busy)?;
    if files.any(|entry| {
        entry.is_ok_and(|fd| std::fs::read_link(fd.path()).is_ok_and(|link| link == target))
    }) {
        Ok(())
    } else {
        Err(Error::Busy)
    }
}

#[cfg(any(target_os = "macos", windows))]
pub(super) fn check(pid: u32, address: SocketAddrV4) -> Result<(), Error> {
    unsafe extern "C" {
        fn local_listener_owned(pid: u32, port: u16) -> std::ffi::c_int;
    }
    // SAFETY: the SDK shim takes only scalar values and retains no state.
    if unsafe { local_listener_owned(pid, address.port()) } == 1 {
        Ok(())
    } else {
        Err(Error::Busy)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(super) fn check(_pid: u32, _address: SocketAddrV4) -> Result<(), Error> {
    Err(Error::Package)
}
