//! Starting the daemon outside a job that ends with Tern, as herdr does:
//! a job that kills its processes when it closes (as some terminals and
//! OpenSSH put their programs in) and doesn't let them break away would end
//! the daemon, and every terminal, with the Tern that started it. WMI's
//! `Win32_Process.Create` starts the process from its own service, in no
//! job of ours.

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::ptr::null_mut;

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CoUninitialize, EOAC_NONE,
    RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARENUM, VARIANT, VT_ARRAY, VT_BSTR};
use windows::Win32::System::Wmi::{IWbemClassObject, IWbemLocator, IWbemServices, WBEM_GENERIC_FLAG_TYPE, WbemLocator};
use windows::core::{BSTR, IUnknown, Interface, PCWSTR, w};
use windows_sys::Win32::System::JobObjects::{
    IsProcessInJob, JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, QueryInformationJobObject,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const DETACHED_PROCESS: u32 = 0x0000_0008;
/// `RPC_C_AUTHN_WINNT`.
const AUTHN_WINNT: u32 = 10;

/// Whether this process is in a job that would end a child with it: one
/// that kills its processes when it closes, and lets none break away.
pub fn job_ends_children() -> bool {
    let mut in_job = 0;
    // SAFETY: `in_job` is a writable BOOL; a null job asks of any job.
    if unsafe { IsProcessInJob(GetCurrentProcess(), null_mut(), &mut in_job) } == 0 || in_job == 0 {
        return false;
    }
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is writable and its size is given; a null job is ours.
    let ok = unsafe {
        QueryInformationJobObject(
            null_mut(),
            JobObjectExtendedLimitInformation,
            (&raw mut info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            null_mut(),
        )
    } != 0;
    let flags = info.BasicLimitInformation.LimitFlags;
    ok && flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0
        && flags & (JOB_OBJECT_LIMIT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK) == 0
}

/// Start `exe args` detached, in `cwd`, with exactly `env`, through WMI.
/// Returns its process id. It gets no standard handles: it opens its log
/// itself.
pub fn spawn(exe: &Path, args: &[&str], cwd: &Path, env: &[(OsString, OsString)]) -> io::Result<u32> {
    let command_line = std::iter::once(exe.as_os_str().to_owned())
        .chain(args.iter().map(OsString::from))
        .map(|a| unicode(&a).map(|a| quote_arg(&a)))
        .collect::<io::Result<Vec<_>>>()?
        .join(" ");
    let cwd = unicode(cwd.as_os_str())?;
    let env = env.iter().map(|(k, v)| Ok(format!("{}={}", unicode(k)?, unicode(v)?))).collect::<io::Result<Vec<_>>>()?;
    // COM on a thread of its own: the caller's apartment stays as it is.
    std::thread::spawn(move || {
        // SAFETY: paired with CoUninitialize below, on this thread.
        let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if init.is_err() {
            return Err(io::Error::other(format!("COM: {init:?}")));
        }
        // SAFETY: COM calls on this initialized thread, with live arguments.
        let result = unsafe { create(&command_line, &cwd, &env) };
        unsafe { CoUninitialize() };
        result.map_err(|e| io::Error::other(format!("WMI Win32_Process.Create: {e}")))?
    })
    .join()
    .map_err(|_| io::Error::other("WMI thread panicked"))?
}

/// `Win32_Process.Create`: the process id, or why it failed.
unsafe fn create(command_line: &str, cwd: &str, env: &[String]) -> windows::core::Result<io::Result<u32>> {
    let none = WBEM_GENERIC_FLAG_TYPE(0);
    unsafe {
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
        let services: IWbemServices =
            locator.ConnectServer(&BSTR::from(r"ROOT\CIMV2"), &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None)?;
        // The process starts as the caller.
        CoSetProxyBlanket(&services, AUTHN_WINNT, 0, PCWSTR::null(), RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, None, EOAC_NONE)?;

        let class = |name: &str| -> windows::core::Result<IWbemClassObject> {
            let mut class = None;
            services.GetObject(&BSTR::from(name), none, None, Some(&mut class), None)?;
            class.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_POINTER))
        };
        let (mut input, mut output) = (None, None);
        class("Win32_Process")?.GetMethod(w!("Create"), 0, &mut input, &mut output)?;
        let input = input.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_POINTER))?.SpawnInstance(0)?;
        input.Put(w!("CommandLine"), 0, &VARIANT::from(BSTR::from(command_line)), 0)?;
        input.Put(w!("CurrentDirectory"), 0, &VARIANT::from(BSTR::from(cwd)), 0)?;

        let startup = class("Win32_ProcessStartup")?.SpawnInstance(0)?;
        startup.Put(w!("CreateFlags"), 0, &VARIANT::from(DETACHED_PROCESS as i32), 0)?;
        startup.Put(w!("EnvironmentVariables"), 0, &string_array(env)?, 0)?;
        input.Put(w!("ProcessStartupInformation"), 0, &VARIANT::from(startup.cast::<IUnknown>()?), 0)?;

        let mut out = None;
        services.ExecMethod(&BSTR::from("Win32_Process"), &BSTR::from("Create"), none, None, &input, Some(&mut out), None)?;
        let out = out.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_POINTER))?;
        let get = |name: PCWSTR| -> windows::core::Result<u32> {
            let mut v = VARIANT::default();
            out.Get(name, 0, &mut v, None, None)?;
            u32::try_from(&v).or_else(|_| i32::try_from(&v).map(|n| n as u32))
        };
        let code = get(w!("ReturnValue"))?;
        if code != 0 {
            return Ok(Err(io::Error::other(format!("it returned {code}"))));
        }
        Ok(get(w!("ProcessId")).map_err(|e| io::Error::other(format!("no process id: {e}"))))
    }
}

/// `items` as a VARIANT of a BSTR array, as `string[]` properties take.
unsafe fn string_array(items: &[String]) -> windows::core::Result<VARIANT> {
    unsafe {
        let array = SafeArrayCreateVector(VT_BSTR, 0, items.len() as u32);
        if array.is_null() {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_OUTOFMEMORY));
        }
        let mut v = VARIANT::default();
        // The VARIANT owns the array from here (VariantClear frees it).
        (*v.Anonymous.Anonymous).vt = VARENUM(VT_ARRAY.0 | VT_BSTR.0);
        (*v.Anonymous.Anonymous).Anonymous.parray = array;
        for (i, item) in items.iter().enumerate() {
            // A BSTR element is passed as the BSTR itself, and copied.
            let s = BSTR::from(item.as_str());
            SafeArrayPutElement(array, &(i as i32), s.as_ptr().cast())?;
        }
        Ok(v)
    }
}

fn unicode(s: &std::ffi::OsStr) -> io::Result<String> {
    s.to_str().map(str::to_owned).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("{} is not valid Unicode", s.display())))
}

/// `arg` quoted for a command line as the MSVC runtime splits it.
fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
        return arg.to_owned();
    }
    let mut out = String::from('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            },
            c => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            },
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_quoted_as_msvc_splits_them() {
        assert_eq!(quote_arg("--server"), "--server");
        assert_eq!(quote_arg(r"C:\Users\A B\tern.exe"), r#""C:\Users\A B\tern.exe""#);
        assert_eq!(quote_arg(""), r#""""#);
        assert_eq!(quote_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_arg(r"C:\dir with space\"), r#""C:\dir with space\\""#);
    }
}
