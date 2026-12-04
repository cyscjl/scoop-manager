#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    OpenUpdates,
    SyncBuckets,
    OpenGitInstall,
    CheckAppUpdate,
    OpenSettings,
    Quit,
}

#[cfg(windows)]
mod imp {
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicUsize, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    use cpui::Waker;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, BOOL, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT,
        POINT, WPARAM,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{
        CreateMutexW, OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD,
        NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
        DispatchMessageW, EnumWindows, FindWindowW, GetCursorPos, GetMessageW, GetWindowLongPtrW,
        GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, LoadIconW,
        LoadImageW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
        SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TrackPopupMenu, TranslateMessage,
        GWLP_USERDATA, HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, MF_SEPARATOR,
        MF_STRING, MSG, SW_HIDE, SW_RESTORE, SW_SHOW, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_DESTROY, WM_LBUTTONDBLCLK,
        WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    use super::TrayCommand;

    const TRAY_UID: u32 = 1;
    const WM_TRAY_ICON: u32 = WM_APP + 1;
    const WM_TRAY_UPDATE_TIP: u32 = WM_APP + 2;
    const WM_TRAY_BALLOON: u32 = WM_APP + 3;
    const WM_TRAY_ACTIVATE_APP: u32 = WM_APP + 4;

    const SINGLE_INSTANCE_MUTEX: &str = "Local\\ScoopManagerSingleInstanceMutex";

    const CMD_TOGGLE_WINDOW: usize = 1001;
    const CMD_UPDATES: usize = 1002;
    const CMD_SYNC_BUCKETS: usize = 1003;
    const CMD_GIT_INSTALL: usize = 1004;
    const CMD_SETTINGS: usize = 1005;
    const CMD_QUIT: usize = 1006;
    const CMD_CHECK_APP_UPDATE: usize = 1007;

    static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
    static FORCE_QUIT: AtomicBool = AtomicBool::new(false);
    static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn write_wide_fixed<const N: usize>(dst: &mut [u16; N], text: &str) {
        dst.fill(0);
        if N == 0 {
            return;
        }
        for (slot, unit) in dst.iter_mut().take(N - 1).zip(text.encode_utf16()) {
            *slot = unit;
        }
    }

    unsafe extern "system" fn enum_find_main_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let target_pid = lparam as u32;
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != target_pid {
            return 1;
        }
        let mut title_buf = [0u16; 128];
        let len = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        if len > 0 {
            let title = String::from_utf16_lossy(&title_buf[..len as usize]);
            if title.contains("Scoop Manager") {
                MAIN_HWND.store(hwnd as isize, Ordering::SeqCst);
                return 0;
            }
        }
        1
    }

    pub fn capture_main_window() {
        if MAIN_HWND.load(Ordering::SeqCst) != 0 {
            return;
        }
        let pid = std::process::id();
        unsafe {
            EnumWindows(Some(enum_find_main_window), pid as LPARAM);
        }
    }

    pub fn is_main_window_visible() -> bool {
        capture_main_window();
        let raw = MAIN_HWND.load(Ordering::SeqCst);
        if raw == 0 {
            return true;
        }
        unsafe { IsWindowVisible(raw as HWND) != 0 }
    }

    pub fn show_main_window() {
        capture_main_window();
        let raw = MAIN_HWND.load(Ordering::SeqCst);
        if raw == 0 {
            return;
        }
        let hwnd = raw as HWND;
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
    }

    pub fn hide_main_window() -> bool {
        capture_main_window();
        let raw = MAIN_HWND.load(Ordering::SeqCst);
        if raw == 0 {
            return false;
        }
        unsafe {
            ShowWindow(raw as HWND, SW_HIDE);
        }
        true
    }

    pub fn hide_main_window_if_visible() -> bool {
        capture_main_window();
        let raw = MAIN_HWND.load(Ordering::SeqCst);
        if raw == 0 {
            return false;
        }
        let hwnd = raw as HWND;
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return false;
            }
            ShowWindow(hwnd, SW_HIDE);
        }
        true
    }

    pub fn wake_when_main_window_visible(waker: Waker) {
        std::thread::spawn(move || {
            for _ in 0..200 {
                capture_main_window();
                let raw = MAIN_HWND.load(Ordering::SeqCst);
                if raw != 0 && unsafe { IsWindowVisible(raw as HWND) != 0 } {
                    waker.wake();
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        });
    }

    pub fn is_force_quit_requested() -> bool {
        FORCE_QUIT.load(Ordering::SeqCst)
    }

    pub fn request_force_quit() {
        FORCE_QUIT.store(true, Ordering::SeqCst);
        capture_main_window();
        let raw = MAIN_HWND.load(Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                PostMessageW(raw as HWND, WM_CLOSE, 0, 0);
            }
        }
    }

    pub struct SingleInstanceGuard {
        handle: HANDLE,
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    CloseHandle(self.handle);
                }
                self.handle = null_mut();
            }
        }
    }

    pub fn wait_for_process_exit(pid: u32, timeout_ms: u32) {
        if pid == 0 || pid == std::process::id() {
            return;
        }
        unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if !handle.is_null() {
                WaitForSingleObject(handle, timeout_ms);
                CloseHandle(handle);
            }
        }
    }

    unsafe extern "system" fn enum_activate_other_main_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let self_pid = lparam as u32;
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || pid == self_pid {
            return 1;
        }
        let mut title_buf = [0u16; 128];
        let len = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        if len > 0 {
            let title = String::from_utf16_lossy(&title_buf[..len as usize]);
            if title == "Scoop Manager" {
                ShowWindow(hwnd, SW_SHOW);
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                }
                SetForegroundWindow(hwnd);
                return 0;
            }
        }
        1
    }

    pub fn activate_existing_instance() {
        unsafe {
            let class_w = to_wide_null("ScoopManagerTrayClass");
            let title_w = to_wide_null("ScoopManagerTrayHost");
            let tray_hwnd = FindWindowW(class_w.as_ptr(), title_w.as_ptr());
            if !tray_hwnd.is_null() {
                let mut pid: u32 = 0;
                GetWindowThreadProcessId(tray_hwnd, &mut pid);
                if pid != 0 && pid != std::process::id() {
                    PostMessageW(tray_hwnd, WM_TRAY_ACTIVATE_APP, 0, 0);
                }
            }
            EnumWindows(
                Some(enum_activate_other_main_window),
                std::process::id() as LPARAM,
            );
        }
    }

    /// Acquires a per-user named mutex so only one Scoop Manager instance runs at a time.
    /// Returns `None` if another instance is already running (after attempting to bring it to front).
    pub fn acquire_single_instance(wait_retries: u32) -> Option<SingleInstanceGuard> {
        let name = to_wide_null(SINGLE_INSTANCE_MUTEX);
        for attempt in 0..=wait_retries {
            unsafe {
                let handle = CreateMutexW(null(), 0, name.as_ptr());
                if handle.is_null() {
                    // If OS failed to create mutex unexpectedly, do not block startup.
                    return Some(SingleInstanceGuard { handle: null_mut() });
                }
                if GetLastError() != ERROR_ALREADY_EXISTS {
                    return Some(SingleInstanceGuard { handle });
                }
                CloseHandle(handle);
            }
            if attempt < wait_retries {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        activate_existing_instance();
        None
    }

    struct TrayShared {
        tx: Sender<TrayCommand>,
        waker: Waker,
        updatable_count: AtomicUsize,
        tooltip: Mutex<String>,
        app_update_version: Mutex<Option<String>>,
        pending_balloon: Mutex<Option<(String, String)>>,
    }

    struct TrayWindowData {
        shared: Arc<TrayShared>,
        icon: HICON,
    }

    unsafe fn add_or_modify_icon(hwnd: HWND, icon: HICON, tip: &str, add: bool) {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_UID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_ICON;
        nid.hIcon = icon;
        write_wide_fixed(&mut nid.szTip, tip);
        Shell_NotifyIconW(if add { NIM_ADD } else { NIM_MODIFY }, &nid);
    }

    unsafe fn show_balloon_icon(hwnd: HWND, title: &str, body: &str) {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_UID;
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = NIIF_INFO;
        write_wide_fixed(&mut nid.szInfoTitle, title);
        write_wide_fixed(&mut nid.szInfo, body);
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }

    unsafe fn delete_icon(hwnd: HWND) {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_UID;
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }

    unsafe fn show_context_menu(hwnd: HWND, data: &TrayWindowData) {
        let hmenu = CreatePopupMenu();
        if hmenu.is_null() {
            return;
        }

        let visible = is_main_window_visible();
        let toggle_label = to_wide_null(if visible {
            "隐藏到状态栏"
        } else {
            "显示主窗口"
        });
        let updates = data.shared.updatable_count.load(Ordering::Relaxed);
        let updates_str = if updates > 0 {
            format!("可更新软件 ({updates})")
        } else {
            String::from("检查可更新软件")
        };
        let updates_label = to_wide_null(&updates_str);
        let sync_label = to_wide_null("同步软件源 (scoop update)");
        let git_label = to_wide_null("链接安装 (Git Releases)");
        let app_upd_str = data
            .shared
            .app_update_version
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .map(|v| format!("更新 Scoop Manager (v{v})"))
            .unwrap_or_else(|| String::from("检查软件更新"));
        let app_upd_label = to_wide_null(&app_upd_str);
        let settings_label = to_wide_null("设置…");
        let quit_label = to_wide_null("退出 Scoop Manager");

        AppendMenuW(hmenu, MF_STRING, CMD_TOGGLE_WINDOW, toggle_label.as_ptr());
        AppendMenuW(hmenu, MF_SEPARATOR, 0, null());
        AppendMenuW(hmenu, MF_STRING, CMD_UPDATES, updates_label.as_ptr());
        AppendMenuW(hmenu, MF_STRING, CMD_SYNC_BUCKETS, sync_label.as_ptr());
        AppendMenuW(hmenu, MF_STRING, CMD_GIT_INSTALL, git_label.as_ptr());
        AppendMenuW(hmenu, MF_SEPARATOR, 0, null());
        AppendMenuW(hmenu, MF_STRING, CMD_CHECK_APP_UPDATE, app_upd_label.as_ptr());
        AppendMenuW(hmenu, MF_STRING, CMD_SETTINGS, settings_label.as_ptr());
        AppendMenuW(hmenu, MF_SEPARATOR, 0, null());
        AppendMenuW(hmenu, MF_STRING, CMD_QUIT, quit_label.as_ptr());

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        let selected = TrackPopupMenu(
            hmenu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            null(),
        ) as usize;
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(hmenu);

        match selected {
            CMD_TOGGLE_WINDOW => {
                if visible {
                    hide_main_window();
                } else {
                    show_main_window();
                    let _ = data.shared.tx.send(TrayCommand::ShowWindow);
                    data.shared.waker.wake();
                }
            }
            CMD_UPDATES => {
                show_main_window();
                let _ = data.shared.tx.send(TrayCommand::OpenUpdates);
                data.shared.waker.wake();
            }
            CMD_SYNC_BUCKETS => {
                show_main_window();
                let _ = data.shared.tx.send(TrayCommand::SyncBuckets);
                data.shared.waker.wake();
            }
            CMD_GIT_INSTALL => {
                show_main_window();
                let _ = data.shared.tx.send(TrayCommand::OpenGitInstall);
                data.shared.waker.wake();
            }
            CMD_CHECK_APP_UPDATE => {
                show_main_window();
                let _ = data.shared.tx.send(TrayCommand::CheckAppUpdate);
                data.shared.waker.wake();
            }
            CMD_SETTINGS => {
                show_main_window();
                let _ = data.shared.tx.send(TrayCommand::OpenSettings);
                data.shared.waker.wake();
            }
            CMD_QUIT => {
                delete_icon(hwnd);
                let _ = data.shared.tx.send(TrayCommand::Quit);
                request_force_quit();
                data.shared.waker.wake();
                DestroyWindow(hwnd);
            }
            _ => {}
        }
    }

    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayWindowData;
        let tb_created = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);

        if tb_created != 0 && msg == tb_created {
            if let Some(data) = ptr.as_ref() {
                let tip = data
                    .shared
                    .tooltip
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_else(|_| String::from("Scoop Manager"));
                add_or_modify_icon(hwnd, data.icon, &tip, true);
            }
            return 0;
        }

        match msg {
            WM_TRAY_ICON => {
                let event = (lparam as u32) & 0xFFFF;
                if let Some(data) = ptr.as_ref() {
                    match event {
                        WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                            show_main_window();
                            let _ = data.shared.tx.send(TrayCommand::ShowWindow);
                            data.shared.waker.wake();
                        }
                        WM_RBUTTONUP => {
                            show_context_menu(hwnd, data);
                        }
                        _ => {}
                    }
                }
                0
            }
            WM_TRAY_UPDATE_TIP => {
                if let Some(data) = ptr.as_ref() {
                    let tip = data
                        .shared
                        .tooltip
                        .lock()
                        .map(|g| g.clone())
                        .unwrap_or_else(|_| String::from("Scoop Manager"));
                    add_or_modify_icon(hwnd, data.icon, &tip, false);
                }
                0
            }
            WM_TRAY_BALLOON => {
                if let Some(data) = ptr.as_ref() {
                    if let Some((title, body)) = data
                        .shared
                        .pending_balloon
                        .lock()
                        .ok()
                        .and_then(|mut g| g.take())
                    {
                        show_balloon_icon(hwnd, &title, &body);
                    }
                }
                0
            }
            WM_TRAY_ACTIVATE_APP => {
                show_main_window();
                if let Some(data) = ptr.as_ref() {
                    let _ = data.shared.tx.send(TrayCommand::ShowWindow);
                    data.shared.waker.wake();
                }
                0
            }
            WM_CLOSE => {
                delete_icon(hwnd);
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                delete_icon(hwnd);
                if !ptr.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(ptr));
                }
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    pub struct TrayController {
        tray_hwnd: Arc<AtomicIsize>,
        shared: Arc<TrayShared>,
        thread: Option<JoinHandle<()>>,
    }

    impl TrayController {
        pub fn start(tx: Sender<TrayCommand>, waker: Waker) -> Option<Self> {
            let shared = Arc::new(TrayShared {
                tx,
                waker,
                updatable_count: AtomicUsize::new(0),
                tooltip: Mutex::new(String::from("Scoop Manager")),
                app_update_version: Mutex::new(None),
                pending_balloon: Mutex::new(None),
            });
            let tray_hwnd = Arc::new(AtomicIsize::new(0));
            let shared_bg = Arc::clone(&shared);
            let hwnd_bg = Arc::clone(&tray_hwnd);

            let handle = std::thread::spawn(move || unsafe {
                let hinst = GetModuleHandleW(null());
                let class_name = to_wide_null("ScoopManagerTrayClass");

                let tb_msg_name = to_wide_null("TaskbarCreated");
                let tb_msg = RegisterWindowMessageW(tb_msg_name.as_ptr());
                TASKBAR_CREATED_MSG.store(tb_msg, Ordering::Relaxed);

                let wc = WNDCLASSW {
                    style: 0,
                    lpfnWndProc: Some(wndproc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinst,
                    hIcon: null_mut(),
                    hCursor: null_mut(),
                    hbrBackground: null_mut(),
                    lpszMenuName: null(),
                    lpszClassName: class_name.as_ptr(),
                };
                RegisterClassW(&wc);

                let hwnd = CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    to_wide_null("ScoopManagerTrayHost").as_ptr(),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    hinst,
                    null(),
                );
                if hwnd.is_null() {
                    return;
                }

                let mut icon = LoadImageW(
                    hinst,
                    1usize as *const u16,
                    IMAGE_ICON,
                    0,
                    0,
                    LR_DEFAULTSIZE | LR_SHARED,
                ) as HICON;
                if icon.is_null() {
                    icon = LoadIconW(null_mut(), IDI_APPLICATION);
                }

                let boxed = Box::new(TrayWindowData {
                    shared: Arc::clone(&shared_bg),
                    icon,
                });
                let data_ptr = Box::into_raw(boxed);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, data_ptr as isize);
                hwnd_bg.store(hwnd as isize, Ordering::SeqCst);

                add_or_modify_icon(hwnd, icon, "Scoop Manager", true);

                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                hwnd_bg.store(0, Ordering::SeqCst);
            });

            Some(Self {
                tray_hwnd,
                shared,
                thread: Some(handle),
            })
        }

        pub fn update_status(
            &self,
            updatable_count: usize,
            active_task: Option<&str>,
            app_update_version: Option<&str>,
        ) {
            self.shared
                .updatable_count
                .store(updatable_count, Ordering::Relaxed);

            if let Ok(mut guard) = self.shared.app_update_version.lock() {
                let next = app_update_version.map(str::to_owned);
                if *guard != next {
                    *guard = next;
                }
            }

            let tip = if let Some(task) = active_task {
                format!("Scoop Manager · {task}")
            } else if let Some(ver) = app_update_version {
                if updatable_count > 0 {
                    format!("Scoop Manager · 有新版本 v{ver} · {updatable_count} 个软件可更新")
                } else {
                    format!("Scoop Manager · 有新版本 v{ver}")
                }
            } else if updatable_count > 0 {
                format!("Scoop Manager · {updatable_count} 个可用更新")
            } else {
                String::from("Scoop Manager")
            };

            let changed = if let Ok(mut guard) = self.shared.tooltip.lock() {
                if *guard != tip {
                    *guard = tip;
                    true
                } else {
                    false
                }
            } else {
                false
            };

            if changed {
                let raw = self.tray_hwnd.load(Ordering::SeqCst);
                if raw != 0 {
                    unsafe {
                        PostMessageW(raw as HWND, WM_TRAY_UPDATE_TIP, 0, 0);
                    }
                }
            }
        }

        pub fn show_balloon(&self, title: &str, body: &str) {
            if let Ok(mut guard) = self.shared.pending_balloon.lock() {
                *guard = Some((title.to_owned(), body.to_owned()));
            }
            let raw = self.tray_hwnd.load(Ordering::SeqCst);
            if raw != 0 {
                unsafe {
                    PostMessageW(raw as HWND, WM_TRAY_BALLOON, 0, 0);
                }
            }
        }
    }

    impl Drop for TrayController {
        fn drop(&mut self) {
            let raw = self.tray_hwnd.load(Ordering::SeqCst);
            if raw != 0 {
                unsafe {
                    PostMessageW(raw as HWND, WM_CLOSE, 0, 0);
                }
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::sync::mpsc::Sender;
    use cpui::Waker;
    use super::TrayCommand;

    pub fn capture_main_window() {}
    pub fn is_main_window_visible() -> bool {
        true
    }
    pub fn show_main_window() {}
    pub fn hide_main_window() -> bool {
        false
    }
    pub fn hide_main_window_if_visible() -> bool {
        false
    }
    pub fn wake_when_main_window_visible(_waker: Waker) {}
    pub fn is_force_quit_requested() -> bool {
        false
    }
    pub fn request_force_quit() {}
    pub struct SingleInstanceGuard;
    pub fn wait_for_process_exit(_pid: u32, _timeout_ms: u32) {}
    pub fn activate_existing_instance() {}
    pub fn acquire_single_instance(_wait_retries: u32) -> Option<SingleInstanceGuard> {
        Some(SingleInstanceGuard)
    }

    pub struct TrayController;

    impl TrayController {
        pub fn start(_tx: Sender<TrayCommand>, _waker: Waker) -> Option<Self> {
            None
        }
        pub fn update_status(
            &self,
            _updatable_count: usize,
            _active_task: Option<&str>,
            _app_update_version: Option<&str>,
        ) {
        }
        pub fn show_balloon(&self, _title: &str, _body: &str) {}
    }
}

pub use imp::{
    acquire_single_instance, activate_existing_instance, capture_main_window, hide_main_window,
    hide_main_window_if_visible, is_force_quit_requested, is_main_window_visible,
    request_force_quit, show_main_window, wait_for_process_exit, wake_when_main_window_visible,
    SingleInstanceGuard, TrayController,
};
