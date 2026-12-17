//! Who may use the daemon on Windows, after herdr's rules: Windows' AF_UNIX
//! has no peer credentials, so the daemon's folders admit only this account
//! (and SYSTEM), an elevated daemon's socket admits only elevated clients,
//! and the daemon checks each client's token too.

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, EqualSid, GetSecurityDescriptorDacl, GetSecurityDescriptorSacl, GetSidSubAuthority,
    GetSidSubAuthorityCount, GetTokenInformation, LABEL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};

/// `SECURITY_MANDATORY_HIGH_RID`: an elevated process.
const HIGH_INTEGRITY: u32 = 0x3000;

/// A process's account and integrity level.
struct Identity {
    /// A `TOKEN_USER` and the SID after it (usize keeps it aligned).
    user: Vec<usize>,
    integrity: u32,
}

impl Identity {
    fn current() -> io::Result<Self> {
        // SAFETY: the pseudo handle needs no closing.
        Self::of(unsafe { GetCurrentProcess() })
    }

    /// `None`: the process runs, but its token is closed to us.
    fn of_pid(pid: u32) -> io::Result<Option<Self>> {
        // SAFETY: a plain open; the handle is owned below.
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `h` is a process handle we own.
        let process = unsafe { OwnedHandle::from_raw_handle(h) };
        match Self::of(process.as_raw_handle()) {
            Ok(id) => Ok(Some(id)),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn of(process: HANDLE) -> io::Result<Self> {
        let mut token = null_mut();
        // SAFETY: `token` receives a handle we own.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: as above.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let user = token_info(token.as_raw_handle(), TokenUser)?;
        let label = token_info(token.as_raw_handle(), TokenIntegrityLevel)?;
        // SAFETY: GetTokenInformation filled an aligned TOKEN_MANDATORY_LABEL;
        // the last sub-authority of its SID is the level.
        let integrity = unsafe {
            let sid = (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
            let count = *GetSidSubAuthorityCount(sid);
            if count == 0 { 0 } else { *GetSidSubAuthority(sid, u32::from(count) - 1) }
        };
        Ok(Self { user, integrity })
    }

    fn sid(&self) -> *mut c_void {
        // SAFETY: `user` holds the TOKEN_USER GetTokenInformation wrote.
        unsafe { (*self.user.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn same_account(&self, other: &Self) -> bool {
        // SAFETY: both SIDs live in their identities.
        unsafe { EqualSid(self.sid(), other.sid()) != 0 }
    }

    fn sid_string(&self) -> io::Result<String> {
        let mut s = null_mut();
        // SAFETY: `s` receives a LocalAlloc'd string, freed below.
        if unsafe { ConvertSidToStringSidW(self.sid(), &mut s) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let out = unsafe { wide_to_string(s) };
        unsafe { LocalFree(s.cast()) };
        Ok(out)
    }
}

/// `class` of `token`, in a buffer aligned for its struct.
fn token_info(token: HANDLE, class: i32) -> io::Result<Vec<usize>> {
    let mut needed = 0;
    // SAFETY: a size query; it fails and tells the size.
    unsafe { GetTokenInformation(token, class, null_mut(), 0, &mut needed) };
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
    // SAFETY: `buf` holds `needed` bytes.
    if unsafe { GetTokenInformation(token, class, buf.as_mut_ptr().cast(), needed, &mut needed) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(buf)
}

/// A NUL-terminated wide string.
unsafe fn wide_to_string(p: *const u16) -> String {
    let mut len = 0;
    // SAFETY: the caller passes a NUL-terminated string.
    while unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) })
}

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// A security descriptor from SDDL, freed on drop.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn parse(sddl: &str) -> io::Result<Self> {
        let mut sd = null_mut();
        // SAFETY: `sd` receives a LocalAlloc'd descriptor.
        if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(sddl).as_ptr(), SDDL_REVISION_1, &mut sd, null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(sd))
    }

    /// The parts `info` names, as Windows writes them (so two descriptors
    /// compare alike however they were spelled).
    fn to_sddl(&self, info: u32) -> io::Result<String> {
        let mut s = null_mut();
        // SAFETY: `s` receives a LocalAlloc'd string, freed below.
        if unsafe { ConvertSecurityDescriptorToStringSecurityDescriptorW(self.0, SDDL_REVISION_1, info, &mut s, null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let out = unsafe { wide_to_string(s) };
        unsafe { LocalFree(s.cast()) };
        Ok(out)
    }

    fn dacl(&self) -> *mut ACL {
        let (mut present, mut defaulted, mut acl) = (0, 0, null_mut());
        // SAFETY: reads a pointer into the descriptor, which outlives its use.
        unsafe { GetSecurityDescriptorDacl(self.0, &mut present, &mut acl, &mut defaulted) };
        acl
    }

    fn sacl(&self) -> *mut ACL {
        let (mut present, mut defaulted, mut acl) = (0, 0, null_mut());
        // SAFETY: as `dacl`.
        unsafe { GetSecurityDescriptorSacl(self.0, &mut present, &mut acl, &mut defaulted) };
        acl
    }

    /// What `path` has now, of the parts `info` names.
    fn of_path(path: &Path, info: u32) -> io::Result<Self> {
        let mut sd = null_mut();
        // SAFETY: `sd` receives a LocalAlloc'd descriptor; the other outputs are optional.
        let r = unsafe {
            GetNamedSecurityInfoW(wide(path).as_ptr(), SE_FILE_OBJECT, info, null_mut(), null_mut(), null_mut(), null_mut(), &mut sd)
        };
        if r != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(r as i32));
        }
        Ok(Self(sd))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: LocalAlloc'd by the call that made it.
        unsafe { LocalFree(self.0) };
    }
}

/// Folders already made private by this process.
static PRIVATE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Let only this account and SYSTEM into `dir` and what it holds (as 0700
/// does on Unix): its own rules, none inherited, so administrators and
/// other accounts are out.
pub fn make_private(dir: &Path) -> io::Result<()> {
    if PRIVATE.lock().unwrap().iter().any(|d| d == dir) {
        return Ok(());
    }
    let sid = Identity::current()?.sid_string()?;
    let want = Descriptor::parse(&format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{sid})"))?;
    // Setting it walks everything below: only when it differs.
    if Descriptor::of_path(dir, DACL_SECURITY_INFORMATION)?.to_sddl(DACL_SECURITY_INFORMATION)?
        != want.to_sddl(DACL_SECURITY_INFORMATION)?
    {
        // SAFETY: the ACL lives in `want` for the call.
        let r = unsafe {
            SetNamedSecurityInfoW(
                wide(dir).as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                want.dacl(),
                null_mut(),
            )
        };
        if r != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(r as i32));
        }
    }
    PRIVATE.lock().unwrap().push(dir.to_path_buf());
    Ok(())
}

/// Keep processes that aren't elevated from writing to (so connecting to)
/// an elevated daemon's socket: this account's folder alone can't tell an
/// administrator's window from an ordinary one.
pub fn guard_socket(sock: &Path) -> io::Result<()> {
    if Identity::current()?.integrity < HIGH_INTEGRITY {
        return Ok(());
    }
    let label = Descriptor::parse("S:(ML;;NWNR;;;HI)")?;
    // SAFETY: the ACL lives in `label` for the call.
    let r = unsafe {
        SetNamedSecurityInfoW(
            wide(sock).as_ptr(),
            SE_FILE_OBJECT,
            LABEL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            label.sacl(),
        )
    };
    if r != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(r as i32));
    }
    Ok(())
}

/// Whether process `pid` (the other end of a socket) may use the daemon:
/// it runs as this account, at this integrity level or above, so a
/// sandboxed or lower process can't drive the terminals, nor an ordinary one
/// an elevated daemon's. One whose token can't be read runs above us (the
/// folder's rules let only this account in), which is allowed.
pub fn peer_allowed(pid: u32) -> bool {
    let Ok(me) = Identity::current() else { return false };
    match Identity::of_pid(pid) {
        Ok(Some(peer)) => peer.same_account(&me) && peer.integrity >= me.integrity,
        Ok(None) => true,
        Err(e) => {
            log::warn!("can't check process {pid}: {e}");
            false
        },
    }
}

/// The message for a connection the daemon's rules refused.
pub fn refused_message(e: io::Error) -> io::Error {
    if e.kind() != io::ErrorKind::PermissionDenied {
        return e;
    }
    io::Error::new(
        e.kind(),
        format!(
            "Tern's background server runs as administrator: open Tern as administrator to reach its terminals, \
             or quit them there to start an ordinary one ({e})"
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_may_use_its_own_daemon() {
        assert!(peer_allowed(std::process::id()));
    }

    #[test]
    fn a_private_dir_keeps_only_this_account_and_system() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("mux");
        std::fs::create_dir(&dir).unwrap();
        make_private(&dir).unwrap();
        let sddl = Descriptor::of_path(&dir, DACL_SECURITY_INFORMATION).unwrap().to_sddl(DACL_SECURITY_INFORMATION).unwrap();
        // The account as SDDL writes it: a well-known one by its alias
        // (the built-in Administrator, as on CI, is `LA`).
        let sid = Identity::current().unwrap().sid_string().unwrap();
        let written = Descriptor::parse(&format!("D:(A;;FA;;;{sid})")).unwrap().to_sddl(DACL_SECURITY_INFORMATION).unwrap();
        let account = written.trim_end_matches(')').rsplit(';').next().unwrap().to_owned();
        assert!(sddl.starts_with("D:P"), "{sddl}");
        assert!(sddl.contains(";;;SY)") && sddl.contains(&format!(";;;{account})")), "{sddl} ({sid} is {account})");
        assert_eq!(sddl.matches('(').count(), 2, "{sddl}");
        // What it holds inherits that.
        std::fs::write(dir.join("f"), "").unwrap();
        let f = Descriptor::of_path(&dir.join("f"), DACL_SECURITY_INFORMATION).unwrap().to_sddl(DACL_SECURITY_INFORMATION).unwrap();
        assert_eq!(f.matches('(').count(), 2, "{f}");
    }
}
