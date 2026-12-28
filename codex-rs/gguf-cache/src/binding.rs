//! A launch proof is never serialized. Its owner must also check that the
//! particular child which inherited this file is still alive and owns its port.
use super::*;
use std::fs::File as Handle;

pub struct VerifiedFile {
    handle: Handle,
    home: PathBuf,
    path: PathBuf,
    id: String,
    digest: [u8; 32],
    stamp: Stamp,
}

impl VerifiedFile {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn handle(&self) -> &Handle {
        &self.handle
    }

    pub fn current(&self, home: &Path, id: &str) -> bool {
        lookup(id).is_ok_and(|model| self.matches(home, id, &model))
    }

    pub(super) fn matches(&self, home: &Path, id: &str, model: &Model<'_>) -> bool {
        self.home == home
            && self.id == id
            && self.digest == model.digest
            && checked_path(home, model).is_ok_and(|path| path == self.path)
            && open(&self.path)
                .and_then(|file| stamp(&file))
                .is_ok_and(|s| s == self.stamp)
            && stamp(&self.handle).is_ok_and(|s| s == self.stamp && s.size == model.size)
    }
}

fn checked_path(home: &Path, model: &Model<'_>) -> Result<PathBuf, Error> {
    let root = model_home(home, false)?;
    let path = model.path(&root, false)?;
    if !regular_file_exists(&path)? {
        return Err(io::Error::from(io::ErrorKind::NotFound).into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let owner = home.metadata()?.uid();
        for component in path.ancestors().take_while(|p| *p != root) {
            let meta = component.symlink_metadata()?;
            if meta.uid() != owner || meta.mode() & 0o022 != 0 || meta.is_symlink() {
                return Err(Error::UnsafePath);
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        for component in path.ancestors().take_while(|p| *p != root) {
            if component.symlink_metadata()?.file_attributes() & 0x400 != 0 {
                return Err(Error::UnsafePath);
            }
        }
    }
    Ok(path)
}

fn open(path: &Path) -> io::Result<Handle> {
    let mut opts = Handle::options();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // No concurrent writers or delete/rename sharing. Open the reparse
        // point itself so a raced-in redirect cannot supply a trusted handle.
        opts.share_mode(1).custom_flags(0x00200000);
    }
    opts.open(path)
}

pub async fn open_verified(
    home: &Path,
    id: &str,
    cancel: &CancellationToken,
) -> Result<Option<VerifiedFile>, Error> {
    let model = lookup(id)?;
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Error::Cancelled),
        result = bind(home, id, &model) => match result {
            Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            other => other.map(Some),
        },
    }
}

pub(super) async fn bind(home: &Path, id: &str, model: &Model<'_>) -> Result<VerifiedFile, Error> {
    let path = checked_path(home, model)?;
    let handle = open(&path)?;
    let stamp = stamp(&handle)?;
    let mut file = File::from_std(handle.try_clone()?);
    model.verify(&mut file).await?;
    let proof = VerifiedFile {
        handle,
        home: home.into(),
        path,
        id: id.into(),
        digest: model.digest,
        stamp,
    };
    if !proof.matches(home, id, model) {
        return Err(Error::UnsafePath);
    }
    Ok(proof)
}

#[derive(PartialEq, Eq)]
struct Stamp {
    size: u64,
    device: u64,
    file: u128,
    modified: (i64, i64),
    changed: (i64, i64),
    mode: u32,
    #[cfg(unix)]
    owner: u32,
    #[cfg(windows)]
    owner: Vec<u8>,
}

#[cfg(unix)]
fn stamp(file: &Handle) -> io::Result<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    if !m.is_file() || m.nlink() != 1 || m.ino() == 0 || m.mode() & 0o022 != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Stamp {
        size: m.len(),
        device: m.dev(),
        file: m.ino().into(),
        modified: (m.mtime(), m.mtime_nsec()),
        changed: (m.ctime(), m.ctime_nsec()),
        mode: m.mode(),
        owner: m.uid(),
    })
}

#[cfg(windows)]
fn stamp(file: &Handle) -> io::Result<Stamp> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    #[derive(Default)]
    struct FileId {
        volume: u64,
        id: [u8; 16],
    }
    #[repr(C)]
    #[derive(Default)]
    struct Basic {
        created: i64,
        accessed: i64,
        written: i64,
        changed: i64,
        attributes: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct Standard {
        allocated: i64,
        length: i64,
        links: u32,
        deleting: u8,
        directory: u8,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            handle: *mut c_void,
            class: i32,
            out: *mut c_void,
            len: u32,
        ) -> i32;
    }
    let mut id = FileId::default();
    let mut basic = Basic::default();
    let mut standard = Standard::default();
    // SAFETY: SDK FileIdInfo, FileBasicInfo and FileStandardInfo buffers have
    // their C layouts, are writable for the given sizes and live through each call.
    for (class, out, len) in [
        (18, (&raw mut id).cast::<c_void>(), size_of::<FileId>()),
        (0, (&raw mut basic).cast(), size_of::<Basic>()),
        (1, (&raw mut standard).cast(), size_of::<Standard>()),
    ] {
        if unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), class, out, len as u32) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    if standard.links != 1
        || standard.deleting != 0
        || standard.directory != 0
        || basic.attributes & 0x400 != 0
        || basic.changed == 0
        || id.id == [0; 16]
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Stamp {
        size: standard.length as u64,
        device: id.volume,
        file: u128::from_le_bytes(id.id),
        modified: (basic.written, 0),
        changed: (basic.changed, 0),
        mode: basic.attributes,
        owner: owner_sid(file)?,
    })
}

#[cfg(not(any(unix, windows)))]
fn stamp(_: &Handle) -> io::Result<Stamp> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
fn owner_sid(file: &Handle) -> io::Result<Vec<u8>> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetSecurityInfo(
            handle: *mut c_void,
            object_type: u32,
            info: u32,
            owner: *mut *mut c_void,
            group: *mut *mut c_void,
            dacl: *mut *mut c_void,
            sacl: *mut *mut c_void,
            descriptor: *mut *mut c_void,
        ) -> u32;
        fn IsValidSid(sid: *mut c_void) -> i32;
        fn GetLengthSid(sid: *mut c_void) -> u32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(pointer: *mut c_void) -> *mut c_void;
    }
    let mut owner = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION. The returned SID
    // lives inside the allocated descriptor until LocalFree below.
    unsafe {
        let status = GetSecurityInfo(
            file.as_raw_handle(),
            1,
            1,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let result = if owner.is_null() || IsValidSid(owner) == 0 {
            Err(io::ErrorKind::InvalidData.into())
        } else {
            let len = GetLengthSid(owner) as usize;
            Ok(std::slice::from_raw_parts(owner.cast::<u8>(), len).to_vec())
        };
        LocalFree(descriptor);
        result
    }
}
