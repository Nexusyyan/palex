//! Cross-platform single-instance guard and secondary-launch activation bridge.
//!
//! Ensures clicking the pinned taskbar icon, Start Menu shortcut, desktop launcher, or
//! autostart entry while Palex is already running never spawns duplicate processes or
//! duplicate tray icons. Instead, the secondary process grants foreground activation
//! permission (on Windows), notifies the running primary instance to summon and focus
//! the Command Palette, and exits cleanly before initializing Tauri or WebView2.
//!
//! Automated tests setting `PALEX_DATA_DIR` are scoped to a deterministic hash of that
//! directory so isolated runs never collide with a user's live Palex instance while
//! still exercising full cross-process single-instance semantics within the same scope.

use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::autostart::ISOLATION_DATA_DIR_ENV;

const DEFAULT_INSTANCE_SCOPE: &str = "default";
const APP_INSTANCE_ID: &str = "io.github.nexusyyan.palex";
const SECONDARY_RETRY_ATTEMPTS: usize = 60;
const SECONDARY_RETRY_DELAY: Duration = Duration::from_millis(30);

/// Result of attempting to claim primary-instance ownership at process startup.
pub enum SingleInstanceOutcome {
    /// This process owns the single-instance lock and should boot normally.
    Primary(SingleInstanceGuard),
    /// Another primary instance is already running and has been signaled to surface.
    SecondaryNotified,
}

type ActivationCallback = Arc<dyn Fn() + Send + Sync + 'static>;

/// Normalizes an optional `PALEX_DATA_DIR` override into a compact ASCII instance scope key.
pub fn resolve_instance_scope_from_value(data_dir_override: Option<&str>) -> String {
    let Some(raw) = data_dir_override.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_INSTANCE_SCOPE.to_string();
    };

    let mut normalized = raw.replace('\\', "/");
    while normalized.len() > 1 && normalized.ends_with('/') {
        // Keep Windows drive root like `c:/` intact while trimming trailing separators.
        if normalized.len() == 3 && normalized.as_bytes()[1] == b':' {
            break;
        }
        normalized.pop();
    }
    #[cfg(target_os = "windows")]
    let canonical_key = normalized.to_ascii_lowercase();
    #[cfg(not(target_os = "windows"))]
    let canonical_key = normalized;

    let digest = Sha256::digest(canonical_key.as_bytes());
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("data-{hex}")
}

/// Resolves the active instance scope key from the current process environment.
pub fn resolve_instance_scope() -> String {
    let value = std::env::var(ISOLATION_DATA_DIR_ENV).ok();
    resolve_instance_scope_from_value(value.as_deref())
}

/// Claims single-instance ownership for the current environment scope, or signals the
/// existing primary instance to surface the Command Palette.
pub fn acquire_or_notify() -> SingleInstanceOutcome {
    let scope = resolve_instance_scope();
    acquire_or_notify_for_scope(&scope)
}

/// Claims single-instance ownership for an explicit scope key (exposed for tests).
pub fn acquire_or_notify_for_scope(scope: &str) -> SingleInstanceOutcome {
    platform::acquire_or_notify_for_scope(scope)
}

/// Guard holding the OS-level single-instance lock and activation listener.
pub struct SingleInstanceGuard {
    inner: platform::PlatformGuard,
}

impl SingleInstanceGuard {
    /// Installs the callback invoked when a secondary process requests activation.
    ///
    /// On Windows this creates a hidden `HWND_MESSAGE` window on the calling thread
    /// (which must run a Win32 message loop, such as Tauri's main UI thread during `setup`).
    pub fn install_activation_listener<F>(&self, on_activate: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.inner.install_activation_listener(Arc::new(on_activate));
    }

    /// Explicitly releases the activation listener and OS single-instance lock.
    ///
    /// Safe to call multiple times and safe to call before `app.exit(0)` so self-updates
    /// or rapid relaunches never race against a shutting-down instance.
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::ptr;
    use std::sync::Mutex;
    use std::thread;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HWND,
        LPARAM, LRESULT, WPARAM,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW,
        DestroyWindow, FindWindowExW, GWLP_USERDATA, GetWindowLongPtrW, GetWindowThreadProcessId,
        HWND_MESSAGE, MSGFLT_ALLOW, PostMessageW, RegisterClassExW, SMTO_ABORTIFHUNG, SMTO_BLOCK,
        SendMessageTimeoutW, SetWindowLongPtrW, UnregisterClassW, WM_APP, WM_CLOSE, WM_NCDESTROY,
        WNDCLASSEXW,
    };

    use super::{
        APP_INSTANCE_ID, ActivationCallback, SECONDARY_RETRY_ATTEMPTS, SECONDARY_RETRY_DELAY,
        SingleInstanceGuard, SingleInstanceOutcome,
    };

    const WM_PALEX_ACTIVATE: u32 = WM_APP + 0x41;
    const ACTIVATE_ACK: usize = 0x504C_5831;
    const SEND_TIMEOUT_MS: u32 = 3_000;

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn mutex_name_for_scope(scope: &str) -> String {
        format!("Local\\{APP_INSTANCE_ID}.single-instance.{scope}")
    }

    fn window_class_for_scope(scope: &str) -> String {
        format!("PalexSingleInstanceMsg.{scope}")
    }

    fn window_title_for_scope(scope: &str) -> String {
        format!("PalexSingleInstance.{scope}")
    }

    struct Win32State {
        mutex_handle: Option<usize>,
        hwnd: Option<usize>,
        creator_thread_id: u32,
        class_registered: bool,
        class_name_wide: Vec<u16>,
        window_title_wide: Vec<u16>,
    }

    pub struct PlatformGuard {
        state: Mutex<Win32State>,
    }

    impl PlatformGuard {
        fn new(scope: &str, mutex_handle: Option<HANDLE>) -> Self {
            Self {
                state: Mutex::new(Win32State {
                    mutex_handle: mutex_handle.map(|h| h as usize),
                    hwnd: None,
                    creator_thread_id: 0,
                    class_registered: false,
                    class_name_wide: to_wide_null(&window_class_for_scope(scope)),
                    window_title_wide: to_wide_null(&window_title_for_scope(scope)),
                }),
            }
        }

        pub fn install_activation_listener(&self, callback: ActivationCallback) {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            if guard.hwnd.is_some() {
                return;
            }

            // SAFETY: `GetModuleHandleW(null)` returns the current executable module handle.
            let hinstance = unsafe { GetModuleHandleW(ptr::null()) };
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(activation_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: ptr::null_mut(),
                hCursor: ptr::null_mut(),
                hbrBackground: ptr::null_mut(),
                lpszMenuName: ptr::null(),
                lpszClassName: guard.class_name_wide.as_ptr(),
                hIconSm: ptr::null_mut(),
            };

            // SAFETY: `wc` holds valid NUL-terminated UTF-16 class name and static wndproc.
            let atom = unsafe { RegisterClassExW(&wc) };
            let class_ok = if atom != 0 {
                guard.class_registered = true;
                true
            } else {
                // SAFETY: Immediately inspects the Win32 error from `RegisterClassExW`.
                unsafe { GetLastError() == ERROR_CLASS_ALREADY_EXISTS }
            };
            if !class_ok {
                eprintln!("[palex] warning: failed to register single-instance window class");
                return;
            }

            // SAFETY: Class is registered and UTF-16 strings are NUL-terminated. Passing null
            // `lpParam` and binding `GWLP_USERDATA` only after creation succeeds guarantees zero
            // double-free or leak paths if `CreateWindowExW` fails.
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    guard.class_name_wide.as_ptr(),
                    guard.window_title_wide.as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    ptr::null_mut(),
                    hinstance,
                    ptr::null(),
                )
            };

            if hwnd.is_null() {
                eprintln!("[palex] warning: failed to create single-instance message window");
                return;
            }

            let cb_ptr = Box::into_raw(Box::new(callback)) as isize;
            // SAFETY: `hwnd` is owned by the current thread (not yet pumping messages) and
            // `WM_NCDESTROY` reclaims `cb_ptr` exactly once.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, cb_ptr);
                // Allow activation notifications even across differing UIPI elevation levels.
                let _ = ChangeWindowMessageFilterEx(
                    hwnd,
                    WM_PALEX_ACTIVATE,
                    MSGFLT_ALLOW,
                    ptr::null_mut(),
                );
            }

            guard.hwnd = Some(hwnd as usize);
            // SAFETY: `GetCurrentThreadId` has no preconditions.
            guard.creator_thread_id = unsafe { GetCurrentThreadId() };
        }

        pub fn shutdown(&self) {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };

            if let Some(raw_hwnd) = guard.hwnd.take() {
                let hwnd = raw_hwnd as HWND;
                // SAFETY: `GetCurrentThreadId` has no preconditions.
                let current_tid = unsafe { GetCurrentThreadId() };
                if current_tid == guard.creator_thread_id {
                    // SAFETY: Called on the exact thread that created `hwnd`.
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    if guard.class_registered {
                        // SAFETY: Unregisters the class after destroying its window.
                        unsafe {
                            let hinstance = GetModuleHandleW(ptr::null());
                            let _ = UnregisterClassW(guard.class_name_wide.as_ptr(), hinstance);
                        }
                        guard.class_registered = false;
                    }
                } else {
                    // SAFETY: Cross-thread close posts `WM_CLOSE`, handled by `activation_wnd_proc`.
                    unsafe {
                        let _ = PostMessageW(hwnd, WM_CLOSE, 0, 0);
                    }
                }
            }

            if let Some(raw_mutex) = guard.mutex_handle.take() {
                // SAFETY: Closes the Win32 mutex handle owned exclusively by this guard once.
                unsafe {
                    let _ = CloseHandle(raw_mutex as HANDLE);
                }
            }
        }
    }

    impl Drop for PlatformGuard {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    unsafe extern "system" fn activation_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_PALEX_ACTIVATE => {
                // SAFETY: Reads pointer stored after creation (zeroed in `WM_NCDESTROY`).
                let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
                if raw != 0 {
                    // SAFETY: `raw` points to a live `Box<ActivationCallback>` until `WM_NCDESTROY`.
                    let cb = unsafe { &*(raw as *const ActivationCallback) };
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb()));
                }
                ACTIVATE_ACK as LRESULT
            }
            WM_CLOSE => {
                // SAFETY: Destroys our own message-only window when requested via `PostMessageW`.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                0
            }
            WM_NCDESTROY => {
                // SAFETY: Atomically clears slot and reclaims the boxed callback exactly once.
                let raw = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
                if raw != 0 {
                    // SAFETY: Reclaims the pointer allocated in `install_activation_listener`.
                    unsafe {
                        drop(Box::from_raw(raw as *mut ActivationCallback));
                    }
                }
                // SAFETY: Completes default window destruction.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            _ => {
                // SAFETY: Standard Win32 default message processing.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }

    fn try_notify_existing_window(class_wide: &[u16], title_wide: &[u16]) -> bool {
        // SAFETY: Searches message-only windows using valid NUL-terminated UTF-16 strings.
        let hwnd = unsafe {
            FindWindowExW(
                HWND_MESSAGE,
                ptr::null_mut(),
                class_wide.as_ptr(),
                title_wide.as_ptr(),
            )
        };
        if hwnd.is_null() {
            return false;
        }

        let mut owner_pid: u32 = 0;
        // SAFETY: `hwnd` is non-null; retrieves the owning primary instance PID.
        unsafe {
            let _ = GetWindowThreadProcessId(hwnd, &mut owner_pid);
            if owner_pid != 0 {
                // Grant foreground focus permission from this newly launched process to the
                // primary instance so `SetForegroundWindow` succeeds without taskbar flashing.
                let _ = AllowSetForegroundWindow(owner_pid);
            }
        }

        let mut ack: usize = 0;
        // SAFETY: Bounded cross-process send with hang abort and valid output pointer `ack`.
        let sent = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_PALEX_ACTIVATE,
                0,
                0,
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                SEND_TIMEOUT_MS,
                &mut ack,
            )
        };
        sent != 0 && ack == ACTIVATE_ACK
    }

    pub fn acquire_or_notify_for_scope(scope: &str) -> SingleInstanceOutcome {
        let mutex_wide = to_wide_null(&mutex_name_for_scope(scope));
        let class_wide = to_wide_null(&window_class_for_scope(scope));
        let title_wide = to_wide_null(&window_title_for_scope(scope));

        for attempt in 0..=SECONDARY_RETRY_ATTEMPTS {
            // SAFETY: `mutex_wide` is NUL-terminated UTF-16; `bInitialOwner = 0` avoids
            // abandoned-mutex ownership semantics while keeping kernel object lifetime.
            let handle = unsafe { CreateMutexW(ptr::null(), 0, mutex_wide.as_ptr()) };
            if handle.is_null() {
                eprintln!("[palex] warning: CreateMutexW failed; continuing without single-instance lock");
                return SingleInstanceOutcome::Primary(SingleInstanceGuard {
                    inner: PlatformGuard::new(scope, None),
                });
            }

            // SAFETY: Immediately checks whether the named mutex already existed.
            let already_exists = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };
            if !already_exists {
                return SingleInstanceOutcome::Primary(SingleInstanceGuard {
                    inner: PlatformGuard::new(scope, Some(handle)),
                });
            }

            // Another instance holds the mutex; attempt to activate its message window.
            let notified = try_notify_existing_window(&class_wide, &title_wide);

            // Release our duplicate handle immediately so if the primary is shutting down,
            // the kernel can destroy the mutex before our next retry attempt.
            // SAFETY: `handle` is non-null and owned by this call.
            unsafe {
                let _ = CloseHandle(handle);
            }

            if notified {
                return SingleInstanceOutcome::SecondaryNotified;
            }

            if attempt < SECONDARY_RETRY_ATTEMPTS {
                thread::sleep(SECONDARY_RETRY_DELAY);
            }
        }

        eprintln!(
            "[palex] warning: existing Palex instance detected for scope '{scope}', \
             but activation window did not respond; exiting duplicate launch"
        );
        SingleInstanceOutcome::SecondaryNotified
    }
}

#[cfg(unix)]
mod platform {
    use std::fs;
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use sha2::{Digest, Sha256};

    use super::{
        ActivationCallback, SECONDARY_RETRY_ATTEMPTS, SECONDARY_RETRY_DELAY, SingleInstanceGuard,
        SingleInstanceOutcome,
    };

    const MAX_UNIX_SOCKET_PATH_BYTES: usize = 96;
    const SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(2);
    const CMD_ACTIVATE: &[u8] = b"ACTIVATE\n";
    const CMD_SHUTDOWN: &[u8] = b"SHUTDOWN\n";
    const ACK_OK: &[u8] = b"OK\n";

    fn short_user_tag() -> String {
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .unwrap_or_else(|_| "user".to_string());
        let digest = Sha256::digest(user.as_bytes());
        let mut hex = String::with_capacity(8);
        for byte in &digest[..4] {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{byte:02x}");
        }
        hex
    }

    fn resolve_unix_socket_path(scope: &str) -> PathBuf {
        let filename = format!("palex-si-{}-{scope}.sock", short_user_tag());
        let preferred_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let preferred = preferred_dir.join(&filename);
        if preferred.as_os_str().as_encoded_bytes().len() <= MAX_UNIX_SOCKET_PATH_BYTES {
            preferred
        } else {
            PathBuf::from("/tmp").join(filename)
        }
    }

    fn try_send_activate(sock_path: &Path) -> Result<bool, ErrorKind> {
        let mut stream = UnixStream::connect(sock_path).map_err(|err| err.kind())?;
        let _ = stream.set_read_timeout(Some(SOCKET_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(SOCKET_IO_TIMEOUT));
        if stream.write_all(CMD_ACTIVATE).is_err() {
            return Ok(false);
        }
        let _ = stream.flush();
        let mut ack = [0u8; 8];
        match stream.read(&mut ack) {
            Ok(n) if n >= 2 && &ack[..2] == b"OK" => Ok(true),
            _ => Ok(false),
        }
    }

    struct UnixState {
        sock_path: Option<PathBuf>,
        listener: Option<UnixListener>,
        worker: Option<JoinHandle<()>>,
        stop_flag: Arc<AtomicBool>,
    }

    pub struct PlatformGuard {
        state: Mutex<UnixState>,
    }

    impl PlatformGuard {
        fn new(sock_path: Option<PathBuf>, listener: Option<UnixListener>) -> Self {
            Self {
                state: Mutex::new(UnixState {
                    sock_path,
                    listener,
                    worker: None,
                    stop_flag: Arc::new(AtomicBool::new(false)),
                }),
            }
        }

        pub fn install_activation_listener(&self, callback: ActivationCallback) {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            if guard.worker.is_some() {
                return;
            }
            let Some(listener) = guard.listener.take() else {
                return;
            };
            let stop_flag = Arc::clone(&guard.stop_flag);
            let handle = thread::Builder::new()
                .name("palex-single-instance".to_string())
                .spawn(move || {
                    for incoming in listener.incoming() {
                        if stop_flag.load(Ordering::Acquire) {
                            break;
                        }
                        let Ok(mut stream) = incoming else {
                            if stop_flag.load(Ordering::Acquire) {
                                break;
                            }
                            continue;
                        };
                        let _ = stream.set_read_timeout(Some(SOCKET_IO_TIMEOUT));
                        let _ = stream.set_write_timeout(Some(SOCKET_IO_TIMEOUT));
                        let mut buf = [0u8; 32];
                        let Ok(n) = stream.read(&mut buf) else {
                            continue;
                        };
                        let cmd = std::str::from_utf8(&buf[..n]).unwrap_or("").trim();
                        if cmd == "SHUTDOWN" {
                            break;
                        }
                        if cmd == "ACTIVATE" {
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                callback();
                            }));
                            let _ = stream.write_all(ACK_OK);
                            let _ = stream.flush();
                        }
                    }
                });
            if let Ok(join_handle) = handle {
                guard.worker = Some(join_handle);
            }
        }

        pub fn shutdown(&self) {
            let (sock_path, worker) = {
                let Ok(mut guard) = self.state.lock() else {
                    return;
                };
                guard.stop_flag.store(true, Ordering::Release);
                // Drop unbound listener if `install_activation_listener` was never called.
                let _ = guard.listener.take();
                (guard.sock_path.take(), guard.worker.take())
            };

            if let Some(ref path) = sock_path
                && worker.is_some()
                && let Ok(mut stream) = UnixStream::connect(path)
            {
                let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
                let _ = stream.write_all(CMD_SHUTDOWN);
                let _ = stream.flush();
            }

            if let Some(handle) = worker {
                let _ = handle.join();
            }
            if let Some(path) = sock_path {
                let _ = fs::remove_file(path);
            }
        }
    }

    impl Drop for PlatformGuard {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    pub fn acquire_or_notify_for_scope(scope: &str) -> SingleInstanceOutcome {
        let sock_path = resolve_unix_socket_path(scope);

        for attempt in 0..=SECONDARY_RETRY_ATTEMPTS {
            match try_send_activate(&sock_path) {
                Ok(true) => return SingleInstanceOutcome::SecondaryNotified,
                Ok(false) => {
                    if attempt < SECONDARY_RETRY_ATTEMPTS {
                        thread::sleep(SECONDARY_RETRY_DELAY);
                        continue;
                    }
                    return SingleInstanceOutcome::SecondaryNotified;
                }
                Err(ErrorKind::ConnectionRefused) => {
                    // Stale socket left behind by an uncleanly terminated process.
                    let _ = fs::remove_file(&sock_path);
                }
                Err(ErrorKind::NotFound) => {}
                Err(_) => {
                    if attempt < SECONDARY_RETRY_ATTEMPTS {
                        thread::sleep(SECONDARY_RETRY_DELAY);
                        continue;
                    }
                }
            }

            match UnixListener::bind(&sock_path) {
                Ok(listener) => {
                    let _ = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600));
                    return SingleInstanceOutcome::Primary(SingleInstanceGuard {
                        inner: PlatformGuard::new(Some(sock_path), Some(listener)),
                    });
                }
                Err(err) if err.kind() == ErrorKind::AddrInUse => {
                    if attempt < SECONDARY_RETRY_ATTEMPTS {
                        thread::sleep(SECONDARY_RETRY_DELAY);
                    }
                }
                Err(err) => {
                    eprintln!(
                        "[palex] warning: failed to bind single-instance socket '{}': {err}",
                        sock_path.display()
                    );
                    return SingleInstanceOutcome::Primary(SingleInstanceGuard {
                        inner: PlatformGuard::new(None, None),
                    });
                }
            }
        }

        eprintln!(
            "[palex] warning: existing Palex instance detected for scope '{scope}', \
             but activation socket did not respond; exiting duplicate launch"
        );
        SingleInstanceOutcome::SecondaryNotified
    }
}

#[cfg(not(any(target_os = "windows", unix)))]
mod platform {
    use super::{ActivationCallback, SingleInstanceGuard, SingleInstanceOutcome};

    pub struct PlatformGuard;

    impl PlatformGuard {
        pub fn install_activation_listener(&self, _callback: ActivationCallback) {}
        pub fn shutdown(&self) {}
    }

    pub fn acquire_or_notify_for_scope(_scope: &str) -> SingleInstanceOutcome {
        SingleInstanceOutcome::Primary(SingleInstanceGuard {
            inner: PlatformGuard,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_uses_default_when_env_missing_or_blank() {
        assert_eq!(resolve_instance_scope_from_value(None), "default");
        assert_eq!(resolve_instance_scope_from_value(Some("")), "default");
        assert_eq!(resolve_instance_scope_from_value(Some("   \t\n ")), "default");
    }

    #[test]
    fn scope_hashes_isolated_data_dirs_deterministically() {
        let a = resolve_instance_scope_from_value(Some("C:\\Temp\\Palex-Test\\"));
        let b = resolve_instance_scope_from_value(Some("C:/Temp/Palex-Test"));
        let c = resolve_instance_scope_from_value(Some("C:/Temp/Other-Test"));

        assert!(a.starts_with("data-"));
        assert_eq!(a.len(), "data-".len() + 16);
        assert_eq!(a, b);
        assert_ne!(a, c);

        #[cfg(target_os = "windows")]
        {
            let lower = resolve_instance_scope_from_value(Some("c:/temp/palex-test"));
            assert_eq!(a, lower);
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_single_instance_notifies_primary_isolates_scopes_and_releases_on_shutdown() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;
        use std::thread;

        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, TranslateMessage, WM_QUIT,
        };

        let scope = format!("test-win-{}", uuid::Uuid::new_v4().simple());
        let other_scope = format!("test-win-other-{}", uuid::Uuid::new_v4().simple());

        let (ready_tx, ready_rx) = mpsc::channel::<u32>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let activation_count = Arc::new(AtomicUsize::new(0));
        let cb_counter = Arc::clone(&activation_count);
        let thread_scope = scope.clone();

        // Run the primary instance + message loop on a dedicated Win32 GUI thread.
        let primary_thread = thread::spawn(move || {
            let guard = match acquire_or_notify_for_scope(&thread_scope) {
                SingleInstanceOutcome::Primary(g) => g,
                SingleInstanceOutcome::SecondaryNotified => {
                    panic!("expected first acquisition to become primary");
                }
            };
            guard.install_activation_listener(move || {
                cb_counter.fetch_add(1, Ordering::SeqCst);
            });

            // SAFETY: Retrieves this thread's Win32 ID so the test can post `WM_QUIT`.
            let tid = unsafe { GetCurrentThreadId() };
            ready_tx.send(tid).expect("send primary thread id");

            let mut msg: MSG = unsafe { std::mem::zeroed() };
            // SAFETY: Standard Win32 message pump for this thread's hidden activation window.
            while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            guard.shutdown();
            let _ = done_tx.send(());
        });

        let primary_tid = ready_rx.recv().expect("primary thread ready");

        // Second launch in the same scope must notify primary and return SecondaryNotified.
        let second = acquire_or_notify_for_scope(&scope);
        assert!(matches!(second, SingleInstanceOutcome::SecondaryNotified));
        assert_eq!(activation_count.load(Ordering::SeqCst), 1);

        // Third launch in the same scope increments activation count again without blocking.
        let third = acquire_or_notify_for_scope(&scope);
        assert!(matches!(third, SingleInstanceOutcome::SecondaryNotified));
        assert_eq!(activation_count.load(Ordering::SeqCst), 2);

        // Different scope must be completely isolated and acquire Primary cleanly.
        let isolated = acquire_or_notify_for_scope(&other_scope);
        match isolated {
            SingleInstanceOutcome::Primary(other_guard) => other_guard.shutdown(),
            SingleInstanceOutcome::SecondaryNotified => {
                panic!("different scope should not collide with primary scope");
            }
        }

        // Stop primary pump and verify shutdown releases the mutex so a relaunch becomes Primary.
        // SAFETY: Posts `WM_QUIT` to the test message-pump thread to exit cleanly.
        unsafe {
            let _ = PostThreadMessageW(primary_tid, WM_QUIT, 0, 0);
        }
        done_rx.recv().expect("primary shutdown complete");
        primary_thread.join().expect("join primary thread");

        let relaunched = acquire_or_notify_for_scope(&scope);
        match relaunched {
            SingleInstanceOutcome::Primary(guard) => guard.shutdown(),
            SingleInstanceOutcome::SecondaryNotified => {
                panic!("relaunch after primary shutdown should become Primary");
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_secondary_waits_for_delayed_primary_window_and_activates() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;
        use std::thread;

        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, TranslateMessage, WM_QUIT,
        };

        let scope = format!("test-delay-{}", uuid::Uuid::new_v4().simple());
        let (locked_tx, locked_rx) = mpsc::channel::<()>();
        let (tid_tx, tid_rx) = mpsc::channel::<u32>();
        let activation_count = Arc::new(AtomicUsize::new(0));
        let cb_counter = Arc::clone(&activation_count);
        let thread_scope = scope.clone();

        let primary_thread = thread::spawn(move || {
            let guard = match acquire_or_notify_for_scope(&thread_scope) {
                SingleInstanceOutcome::Primary(g) => g,
                SingleInstanceOutcome::SecondaryNotified => panic!("expected primary"),
            };
            locked_tx.send(()).expect("signal mutex acquired");
            // Simulate cold-start work before `setup()` creates the activation window.
            thread::sleep(Duration::from_millis(120));

            guard.install_activation_listener(move || {
                cb_counter.fetch_add(1, Ordering::SeqCst);
            });
            let tid = unsafe { GetCurrentThreadId() };
            tid_tx.send(tid).expect("send primary tid");

            let mut msg: MSG = unsafe { std::mem::zeroed() };
            while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            guard.shutdown();
        });

        locked_rx.recv().expect("primary acquired mutex");
        let secondary = acquire_or_notify_for_scope(&scope);
        assert!(matches!(
            secondary,
            SingleInstanceOutcome::SecondaryNotified
        ));
        assert_eq!(activation_count.load(Ordering::SeqCst), 1);

        let tid = tid_rx.recv().expect("primary tid");
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, 0, 0);
        }
        primary_thread.join().expect("join primary");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_secondary_promotes_to_primary_when_exiting_primary_releases_lock() {
        use std::sync::mpsc;
        use std::thread;

        let scope = format!("test-promote-{}", uuid::Uuid::new_v4().simple());
        let (locked_tx, locked_rx) = mpsc::channel::<()>();
        let thread_scope = scope.clone();

        let exiting_primary = thread::spawn(move || {
            let guard = match acquire_or_notify_for_scope(&thread_scope) {
                SingleInstanceOutcome::Primary(g) => g,
                SingleInstanceOutcome::SecondaryNotified => panic!("expected primary"),
            };
            locked_tx.send(()).expect("signal lock held");
            // Simulate an instance shutting down without an active message window.
            thread::sleep(Duration::from_millis(120));
            guard.shutdown();
        });

        locked_rx.recv().expect("primary acquired mutex");
        let promoted = acquire_or_notify_for_scope(&scope);
        match promoted {
            SingleInstanceOutcome::Primary(guard) => guard.shutdown(),
            SingleInstanceOutcome::SecondaryNotified => {
                panic!("secondary should promote to Primary once exiting instance releases mutex");
            }
        }
        exiting_primary.join().expect("join exiting primary");
    }

    #[cfg(unix)]
    #[test]
    fn unix_single_instance_notifies_primary_isolates_scopes_and_releases_on_shutdown() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let scope = format!("t{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let other_scope = format!("o{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let activation_count = Arc::new(AtomicUsize::new(0));
        let cb_counter = Arc::clone(&activation_count);

        let primary = match acquire_or_notify_for_scope(&scope) {
            SingleInstanceOutcome::Primary(g) => g,
            SingleInstanceOutcome::SecondaryNotified => {
                panic!("expected first unix acquisition to become primary");
            }
        };
        primary.install_activation_listener(move || {
            cb_counter.fetch_add(1, Ordering::SeqCst);
        });

        let second = acquire_or_notify_for_scope(&scope);
        assert!(matches!(second, SingleInstanceOutcome::SecondaryNotified));
        assert_eq!(activation_count.load(Ordering::SeqCst), 1);

        let isolated = acquire_or_notify_for_scope(&other_scope);
        match isolated {
            SingleInstanceOutcome::Primary(other_guard) => other_guard.shutdown(),
            SingleInstanceOutcome::SecondaryNotified => {
                panic!("different unix scope should not collide with primary scope");
            }
        }

        primary.shutdown();

        let relaunched = acquire_or_notify_for_scope(&scope);
        match relaunched {
            SingleInstanceOutcome::Primary(guard) => guard.shutdown(),
            SingleInstanceOutcome::SecondaryNotified => {
                panic!("unix relaunch after primary shutdown should become Primary");
            }
        }
    }
}
