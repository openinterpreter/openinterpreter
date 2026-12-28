use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;

use crate::Error;

// The installer owns digest and provenance checks. At launch reject redirects,
// scripts and wrong-platform resources before disturbing a running model.
pub(super) fn executable(host: &Path) -> Result<PathBuf, Error> {
    let bin = host
        .parent()
        .filter(|p| p.ends_with("bin"))
        .ok_or(Error::Package)?;
    let mut path = bin.parent().ok_or(Error::Package)?.to_owned();
    for component in [
        "codex-resources",
        "llama.cpp",
        if cfg!(windows) {
            "llama-server.exe"
        } else {
            "llama-server"
        },
    ] {
        path.push(component);
        let meta = path.symlink_metadata().map_err(|_| Error::Package)?;
        if meta.is_symlink() {
            return Err(Error::Package);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            // Also reject directory junctions and other reparse points.
            if meta.file_attributes() & 0x400 != 0 {
                return Err(Error::Package);
            }
        }
    }
    let meta = path.metadata().map_err(|_| Error::Package)?;
    if !meta.is_file() {
        return Err(Error::Package);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(Error::Package);
        }
    }
    let mut file = File::open(&path).map_err(|_| Error::Package)?;
    let mut header = [0; 64];
    file.read_exact(&mut header).map_err(|_| Error::Package)?;
    let arm = cfg!(target_arch = "aarch64");
    let valid = match std::env::consts::OS {
        "linux" => {
            header.starts_with(b"\x7fELF\x02\x01")
                && u16::from_le_bytes([header[18], header[19]]) == if arm { 183 } else { 62 }
        }
        "macos" => {
            header.starts_with(b"\xcf\xfa\xed\xfe")
                && header[4..8] == (if arm { 0x0100000cu32 } else { 0x01000007u32 }).to_le_bytes()
        }
        "windows" if header.starts_with(b"MZ") => {
            use std::io::Seek;
            use std::io::SeekFrom;
            let offset = u32::from_le_bytes([header[60], header[61], header[62], header[63]]);
            let mut pe = [0; 6];
            offset <= 1_048_576
                && file.seek(SeekFrom::Start(offset.into())).is_ok()
                && file.read_exact(&mut pe).is_ok()
                && pe.starts_with(b"PE\0\0")
                && u16::from_le_bytes([pe[4], pe[5]]) == if arm { 0xaa64 } else { 0x8664 }
        }
        _ => false,
    };
    if valid && (arm || cfg!(target_arch = "x86_64")) {
        Ok(path)
    } else {
        Err(Error::Package)
    }
}
