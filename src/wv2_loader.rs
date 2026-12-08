use core::ffi::c_void;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::OnceLock;

const EMBEDDED_WV2_DLL: &[u8] = include_bytes!("../assets/WebView2Loader.dll");
const E_FAIL: i32 = -2147467259i32; // 0x80004005

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> isize;
    fn GetProcAddress(h_module: isize, lp_proc_name: *const u8) -> *const c_void;
}

struct LoaderProcs {
    compare_versions: unsafe extern "system" fn(*const u16, *const u16, *mut i32) -> i32,
    create_env: unsafe extern "system" fn(*mut c_void) -> i32,
    create_env_with_opts:
        unsafe extern "system" fn(*const u16, *const u16, *mut c_void, *mut c_void) -> i32,
    get_version: unsafe extern "system" fn(*const u16, *mut *mut u16) -> i32,
    get_version_with_opts:
        unsafe extern "system" fn(*const u16, *mut c_void, *mut *mut u16) -> i32,
}

static LOADER: OnceLock<Option<LoaderProcs>> = OnceLock::new();

fn ensure_loader_dll_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("ProxyLauncher")
        .join("bin");
    let _ = fs::create_dir_all(&base);
    let dll_path = base.join("WebView2Loader.dll");

    let needs_write = match fs::metadata(&dll_path) {
        Ok(meta) => meta.len() != EMBEDDED_WV2_DLL.len() as u64,
        Err(_) => true,
    };
    if needs_write && fs::write(&dll_path, EMBEDDED_WV2_DLL).is_err() {
        let fallback = std::env::temp_dir().join(format!(
            "ProxyLauncher_WebView2Loader_{}.dll",
            std::process::id()
        ));
        fs::write(&fallback, EMBEDDED_WV2_DLL).ok()?;
        return Some(fallback);
    }
    Some(dll_path)
}

fn get_procs() -> Option<&'static LoaderProcs> {
    LOADER
        .get_or_init(|| unsafe {
            let dll_path = ensure_loader_dll_path()?;
            let wide: Vec<u16> = dll_path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let hmod = LoadLibraryW(wide.as_ptr());
            if hmod == 0 {
                return None;
            }

            macro_rules! proc {
                ($name:literal, $ty:ty) => {{
                    let p = GetProcAddress(hmod, concat!($name, "\0").as_ptr());
                    if p.is_null() {
                        return None;
                    }
                    core::mem::transmute::<*const c_void, $ty>(p)
                }};
            }

            Some(LoaderProcs {
                compare_versions: proc!(
                    "CompareBrowserVersions",
                    unsafe extern "system" fn(*const u16, *const u16, *mut i32) -> i32
                ),
                create_env: proc!(
                    "CreateCoreWebView2Environment",
                    unsafe extern "system" fn(*mut c_void) -> i32
                ),
                create_env_with_opts: proc!(
                    "CreateCoreWebView2EnvironmentWithOptions",
                    unsafe extern "system" fn(
                        *const u16,
                        *const u16,
                        *mut c_void,
                        *mut c_void
                    ) -> i32
                ),
                get_version: proc!(
                    "GetAvailableCoreWebView2BrowserVersionString",
                    unsafe extern "system" fn(*const u16, *mut *mut u16) -> i32
                ),
                get_version_with_opts: proc!(
                    "GetAvailableCoreWebView2BrowserVersionStringWithOptions",
                    unsafe extern "system" fn(*const u16, *mut c_void, *mut *mut u16) -> i32
                ),
            })
        })
        .as_ref()
}

#[cfg(not(target_env = "msvc"))]
#[no_mangle]
pub unsafe extern "system" fn CompareBrowserVersions(
    version1: *const u16,
    version2: *const u16,
    result: *mut i32,
) -> i32 {
    match get_procs() {
        Some(p) => (p.compare_versions)(version1, version2, result),
        None => E_FAIL,
    }
}

#[cfg(not(target_env = "msvc"))]
#[no_mangle]
pub unsafe extern "system" fn CreateCoreWebView2Environment(
    environmentcreatedhandler: *mut c_void,
) -> i32 {
    match get_procs() {
        Some(p) => (p.create_env)(environmentcreatedhandler),
        None => E_FAIL,
    }
}

#[cfg(not(target_env = "msvc"))]
#[no_mangle]
pub unsafe extern "system" fn CreateCoreWebView2EnvironmentWithOptions(
    browserexecutablefolder: *const u16,
    userdatafolder: *const u16,
    environmentoptions: *mut c_void,
    environmentcreatedhandler: *mut c_void,
) -> i32 {
    match get_procs() {
        Some(p) => (p.create_env_with_opts)(
            browserexecutablefolder,
            userdatafolder,
            environmentoptions,
            environmentcreatedhandler,
        ),
        None => E_FAIL,
    }
}

#[cfg(not(target_env = "msvc"))]
#[no_mangle]
pub unsafe extern "system" fn GetAvailableCoreWebView2BrowserVersionString(
    browserexecutablefolder: *const u16,
    versioninfo: *mut *mut u16,
) -> i32 {
    match get_procs() {
        Some(p) => (p.get_version)(browserexecutablefolder, versioninfo),
        None => E_FAIL,
    }
}

#[cfg(not(target_env = "msvc"))]
#[no_mangle]
pub unsafe extern "system" fn GetAvailableCoreWebView2BrowserVersionStringWithOptions(
    browserexecutablefolder: *const u16,
    environmentoptions: *mut c_void,
    versioninfo: *mut *mut u16,
) -> i32 {
    match get_procs() {
        Some(p) => (p.get_version_with_opts)(browserexecutablefolder, environmentoptions, versioninfo),
        None => E_FAIL,
    }
}
