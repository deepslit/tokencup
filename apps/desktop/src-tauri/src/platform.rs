#[cfg(any(windows, target_os = "macos"))]
use tauri::{Runtime, WebviewWindow};
use tauri_plugin_global_shortcut::Modifiers;

#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backdrop {
    None,
    #[cfg(windows)]
    Blur,
    #[cfg(windows)]
    Acrylic,
    #[cfg(windows)]
    Mica,
    #[cfg(target_os = "macos")]
    Vibrancy,
}

#[cfg(any(windows, target_os = "macos"))]
impl Backdrop {
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            #[cfg(windows)]
            Self::Blur => "blur",
            #[cfg(windows)]
            Self::Acrylic => "acrylic",
            #[cfg(windows)]
            Self::Mica => "mica",
            #[cfg(target_os = "macos")]
            Self::Vibrancy => "vibrancy",
        }
    }
}

pub fn webview_args<'a, R: tauri::Runtime, M: tauri::Manager<R>>(
    builder: tauri::WebviewWindowBuilder<'a, R, M>,
) -> tauri::WebviewWindowBuilder<'a, R, M> {
    #[cfg(all(windows, debug_assertions))]
    if let Ok(args) = std::env::var("TOKENCUP_WEBVIEW_ARGS") {
        if !args.trim().is_empty() {
            // Wry replaces its defaults when additional_browser_args is supplied.
            let args = format!(
                "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection                  --autoplay-policy=no-user-gesture-required {args}"
            );
            return builder.additional_browser_args(&args);
        }
    }
    builder
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::{Mutex, OnceLock};
    use tauri::window::Color;
    use tokencup_model::ThemePref;
    use windows::core::{s, w, BOOL, PCWSTR};
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };
    use windows::Win32::Graphics::Gdi::{
        CreateRoundRectRgn, DeleteObject, GetMonitorInfoW, MonitorFromWindow, RedrawWindow,
        SetWindowRgn, HRGN, MONITORINFO, MONITOR_DEFAULTTONULL, RDW_ALLCHILDREN, RDW_ERASE,
        RDW_FRAME, RDW_INVALIDATE,
    };
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::Win32::System::Power::{
        GetSystemPowerStatus, RegisterPowerSettingNotification, UnregisterPowerSettingNotification,
        HPOWERNOTIFY, POWERBROADCAST_SETTING, SYSTEM_POWER_STATUS,
    };
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    use windows::Win32::System::SystemServices::GUID_POWER_SAVING_STATUS;
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetShellWindow, GetWindowLongW, GetWindowRect,
        IsIconic, IsWindowVisible, SetWindowLongW, SetWindowPos, SystemParametersInfoW,
        DEVICE_NOTIFY_WINDOW_HANDLE, GWL_EXSTYLE, GWL_STYLE, PBT_POWERSETTINGCHANGE,
        SET_WINDOW_POS_FLAGS, SPI_GETHIGHCONTRAST, SPI_SETHIGHCONTRAST, STYLESTRUCT,
        SWP_FRAMECHANGED, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOREDRAW, SWP_NOSIZE,
        SWP_NOZORDER, SWP_SHOWWINDOW, WINDOWPOS, WINDOW_LONG_PTR_INDEX, WM_DISPLAYCHANGE,
        WM_DPICHANGED, WM_NCDESTROY, WM_POWERBROADCAST, WM_SETTINGCHANGE, WM_STYLECHANGING,
        WM_WINDOWPOSCHANGED, WS_CAPTION, WS_EX_WINDOWEDGE, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
        WS_SYSMENU, WS_THICKFRAME,
    };

    const WIN11: u32 = 22000;
    const WIN11_22H2: u32 = 22621;

    fn personalize_dword(name: PCWSTR) -> Option<u32> {
        let mut value = 0u32;
        let mut size = std::mem::size_of_val(&value) as u32;
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                name,
                RRF_RT_REG_DWORD,
                None,
                Some(std::ptr::from_mut(&mut value).cast()),
                Some(&mut size),
            )
        };
        (result == ERROR_SUCCESS).then_some(value)
    }

    pub fn widget_card_color(theme: ThemePref) -> Color {
        let system_light =
            theme != ThemePref::System || personalize_dword(w!("AppsUseLightTheme")) != Some(0);
        card_color(theme, system_light)
    }

    fn card_color(theme: ThemePref, system_light: bool) -> Color {
        match theme {
            ThemePref::Dark => Color(30, 37, 44, 255),
            ThemePref::System if !system_light => Color(30, 37, 44, 255),
            _ => Color(248, 249, 251, 255),
        }
    }

    pub fn widget_surface_color(active: Backdrop, visible: bool, card: Color) -> Color {
        if visible && active != Backdrop::None {
            // Tao erases with RGB black and WebView2 uses transparent alpha for the glass.
            Color(0, 0, 0, 0)
        } else {
            card
        }
    }

    fn backdrop_for_build(build: u32) -> Backdrop {
        // window-vibrancy 0.8 supports blur from Win10 1809. Its upstream README
        // and issue #47 document acrylic drag lag on Win10 1903+ and Win11 22000,
        // and blur drag lag from Win11 22621. Issue #75 confirms newer acrylic
        // uses a different, system-backdrop API.
        // https://github.com/tauri-apps/window-vibrancy#available-functions
        // https://github.com/tauri-apps/window-vibrancy/issues/47
        // https://github.com/tauri-apps/window-vibrancy/issues/75
        match build {
            WIN11_22H2.. => Backdrop::Acrylic,
            17763.. => Backdrop::Blur,
            _ => Backdrop::None,
        }
    }

    fn windows_build() -> u32 {
        static BUILD: OnceLock<u32> = OnceLock::new();
        *BUILD.get_or_init(|| {
            let mut version = OSVERSIONINFOW {
                dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
                ..Default::default()
            };
            // RtlGetVersion returns the actual build independently of app compatibility manifests.
            let status = unsafe { RtlGetVersion(&mut version) };
            if status.0 >= 0 && version.dwMajorVersion >= 10 {
                version.dwBuildNumber
            } else {
                0
            }
        })
    }

    #[derive(Default)]
    struct DisplaySettings {
        transparency: Option<u32>,
        battery_saver: bool,
        high_contrast: bool,
    }

    impl DisplaySettings {
        fn read() -> Self {
            let mut power = SYSTEM_POWER_STATUS::default();
            let mut contrast = HIGHCONTRASTW {
                cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
                ..Default::default()
            };
            // These APIs only query the current user's display and power settings.
            unsafe {
                Self {
                    transparency: personalize_dword(w!("EnableTransparency")),
                    battery_saver: GetSystemPowerStatus(&mut power).is_ok()
                        && power.SystemStatusFlag & 1 != 0,
                    high_contrast: SystemParametersInfoW(
                        SPI_GETHIGHCONTRAST,
                        contrast.cbSize,
                        Some(std::ptr::from_mut(&mut contrast).cast()),
                        Default::default(),
                    )
                    .is_ok()
                        && contrast.dwFlags.contains(HCF_HIGHCONTRASTON),
                }
            }
        }

        fn backdrop(&self, build: u32) -> (Backdrop, &'static str) {
            if self.transparency == Some(0) {
                (Backdrop::None, "transparency effects off")
            } else if self.battery_saver {
                (Backdrop::None, "battery saver on")
            } else if self.high_contrast {
                (Backdrop::None, "high contrast on")
            } else {
                let backdrop = backdrop_for_build(build);
                let reason = if backdrop == Backdrop::None {
                    "unsupported Windows build"
                } else {
                    "transparency effects on"
                };
                (backdrop, reason)
            }
        }
    }

    pub fn widget_backdrop_choice() -> (Backdrop, &'static str) {
        DisplaySettings::read().backdrop(windows_build())
    }

    fn blur_accent(hwnd: HWND, enabled: bool) -> bool {
        #[repr(C)]
        struct AccentPolicy {
            state: u32,
            flags: u32,
            color: u32,
            animation: u32,
        }
        #[repr(C)]
        struct CompositionAttributeData {
            attribute: u32,
            value: *mut AccentPolicy,
            size: usize,
        }
        type SetCompositionAttribute =
            unsafe extern "system" fn(HWND, *mut CompositionAttributeData) -> BOOL;
        static SET_ATTRIBUTE: OnceLock<Option<SetCompositionAttribute>> = OnceLock::new();
        let setter = SET_ATTRIBUTE.get_or_init(|| unsafe {
            let user32 = GetModuleHandleW(w!("user32.dll")).ok()?;
            let address = GetProcAddress(user32, s!("SetWindowCompositionAttribute"))?;
            Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                SetCompositionAttribute,
            >(address))
        });
        let Some(setter) = setter else { return false };
        // window-vibrancy's blur wrapper discards this BOOL. We need it before exposing black.
        let mut policy = AccentPolicy {
            state: if enabled { 3 } else { 0 },
            flags: if enabled { 2 } else { 0 },
            color: 0,
            animation: 0,
        };
        let mut data = CompositionAttributeData {
            attribute: 0x13, // WCA_ACCENT_POLICY
            value: &mut policy,
            size: std::mem::size_of::<AccentPolicy>(),
        };
        unsafe { setter(hwnd, &mut data).as_bool() }
    }

    fn enable_backdrop<R: Runtime>(window: &WebviewWindow<R>, backdrop: Backdrop) -> bool {
        match backdrop {
            Backdrop::None => false,
            Backdrop::Blur => window.hwnd().is_ok_and(|hwnd| blur_accent(hwnd, true)),
            Backdrop::Acrylic => window_vibrancy::apply_acrylic(window, None).is_ok(),
            Backdrop::Mica => window_vibrancy::apply_mica(window, None).is_ok(),
        }
    }

    pub fn change_widget_backdrop<R: Runtime>(
        window: &WebviewWindow<R>,
        active: Backdrop,
        desired: Backdrop,
    ) -> Backdrop {
        let cleared = match active {
            Backdrop::None => true,
            Backdrop::Blur => window.hwnd().is_ok_and(|hwnd| blur_accent(hwnd, false)),
            Backdrop::Acrylic => window_vibrancy::clear_acrylic(window).is_ok(),
            Backdrop::Mica => window_vibrancy::clear_mica(window).is_ok(),
        };
        if !cleared {
            return Backdrop::None;
        }
        if enable_backdrop(window, desired) {
            desired
        } else if desired == Backdrop::Acrylic && enable_backdrop(window, Backdrop::Mica) {
            Backdrop::Mica
        } else {
            Backdrop::None
        }
    }

    pub fn refresh_widget_backdrop<R: Runtime>(
        window: &WebviewWindow<R>,
        active: Backdrop,
        desired: Backdrop,
        event: BackdropEvent,
    ) -> Backdrop {
        refresh_backdrop(
            active,
            desired,
            event,
            |effect| enable_backdrop(window, effect),
            |effect| change_widget_backdrop(window, active, effect),
        )
    }

    fn refresh_backdrop(
        active: Backdrop,
        desired: Backdrop,
        event: BackdropEvent,
        enable: impl FnOnce(Backdrop) -> bool,
        change: impl FnOnce(Backdrop) -> Backdrop,
    ) -> Backdrop {
        if event == BackdropEvent::Hide {
            return active;
        }
        if active != desired && !(active == Backdrop::Mica && desired == Backdrop::Acrylic) {
            change(desired)
        } else if active != Backdrop::None && !enable(active) {
            Backdrop::None
        } else {
            active
        }
    }

    fn frameless_style(index: WINDOW_LONG_PTR_INDEX, style: u32) -> u32 {
        match index {
            GWL_STYLE => {
                style
                    & !(WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX).0
            }
            GWL_EXSTYLE => style & !WS_EX_WINDOWEDGE.0,
            _ => style,
        }
    }

    fn repaint_widget(hwnd: HWND) {
        // Transparent WebView2 content can expose stale caption pixels in the redirection surface.
        unsafe {
            let _ = RedrawWindow(
                Some(hwnd),
                None,
                None,
                RDW_FRAME | RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }

    struct WidgetSubclass {
        region: bool,
        backdrop_changed: Box<dyn Fn(BackdropEvent)>,
        notifying: Cell<bool>,
        power: Cell<Option<HPOWERNOTIFY>>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum BackdropEvent {
        Settings,
        Show,
        Hide,
        Display,
        Dpi,
    }

    fn backdrop_event(message: u32, flags: SET_WINDOW_POS_FLAGS) -> Option<BackdropEvent> {
        match message {
            WM_SETTINGCHANGE | WM_POWERBROADCAST => Some(BackdropEvent::Settings),
            WM_WINDOWPOSCHANGED if flags.contains(SWP_SHOWWINDOW) => Some(BackdropEvent::Show),
            WM_WINDOWPOSCHANGED if flags.contains(SWP_HIDEWINDOW) => Some(BackdropEvent::Hide),
            WM_DISPLAYCHANGE => Some(BackdropEvent::Display),
            WM_DPICHANGED => Some(BackdropEvent::Dpi),
            _ => None,
        }
    }

    impl Drop for WidgetSubclass {
        fn drop(&mut self) {
            if let Some(power) = self.power.get() {
                let _ = unsafe { UnregisterPowerSettingNotification(power) };
            }
        }
    }

    unsafe extern "system" fn region_frame_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        data: usize,
    ) -> LRESULT {
        // The subclass owns one Rc on the window thread until WM_NCDESTROY.
        let data = data as *const WidgetSubclass;
        let subclass = unsafe { &*data };
        let flags = if message == WM_WINDOWPOSCHANGED {
            unsafe { (*(lparam.0 as *const WINDOWPOS)).flags }
        } else {
            SET_WINDOW_POS_FLAGS::default()
        };
        let event = backdrop_event(message, flags).filter(|event| {
            *event != BackdropEvent::Settings
                || unsafe { display_settings_changed(message, wparam, lparam) }
        });
        let region = subclass.region;
        if let Some(event) = event {
            // Reassert before the next handler can paint, and ignore synchronous notifications
            // from native backdrop APIs. Keep the callback alive if a nested message destroys HWND.
            if !subclass.notifying.replace(true) {
                unsafe { Rc::increment_strong_count(data) };
                let notification = unsafe { Rc::from_raw(data) };
                (notification.backdrop_changed)(event);
                notification.notifying.set(false);
            }
        }
        match message {
            WM_STYLECHANGING if region => {
                // Win32 supplies a writable STYLESTRUCT for this message.
                let styles = unsafe { &mut *(lparam.0 as *mut STYLESTRUCT) };
                styles.styleNew =
                    frameless_style(WINDOW_LONG_PTR_INDEX(wparam.0 as i32), styles.styleNew);
            }
            WM_WINDOWPOSCHANGED if region => unsafe {
                let result = DefSubclassProc(hwnd, message, wparam, lparam);
                // Tao recalculates the frame after rewriting styles. A show also needs
                // a repaint because the initial erase may have been skipped while hidden.
                if (flags.contains(SWP_SHOWWINDOW)
                    || (flags.contains(SWP_FRAMECHANGED) && !flags.contains(SWP_NOREDRAW)))
                    && IsWindowVisible(hwnd).as_bool()
                {
                    repaint_widget(hwnd);
                }
                return result;
            },
            WM_NCDESTROY => unsafe {
                let _ = RemoveWindowSubclass(hwnd, Some(region_frame_proc), id);
                drop(Rc::from_raw(data));
            },
            _ => {}
        }
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }

    unsafe fn display_settings_changed(message: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
        if message == WM_SETTINGCHANGE {
            if wparam.0 == SPI_SETHIGHCONTRAST.0 as usize {
                return true;
            }
            if lparam.0 == 0 {
                return false;
            }
            // WM_SETTINGCHANGE supplies a borrowed, NUL-terminated string.
            let name = PCWSTR(lparam.0 as *const u16);
            let section = unsafe { name.as_wide() };
            return [
                w!("ImmersiveColorSet"),
                w!("Accessibility"),
                w!("HighContrast"),
            ]
            .iter()
            .any(|name| section == unsafe { name.as_wide() });
        }
        wparam.0 == PBT_POWERSETTINGCHANGE as usize
            && lparam.0 != 0
            && unsafe { (*(lparam.0 as *const POWERBROADCAST_SETTING)).PowerSetting }
                == GUID_POWER_SAVING_STATUS
    }

    fn prepare_region_frame(hwnd: HWND) -> bool {
        // Tao hides its caption in WM_NCCALCSIZE, but on Win10 the region can expose
        // the basic non-client frame. Tao also rewrites both styles on show/hide,
        // click-through and topmost changes. Filter only the frame bits in those writes.
        // Drag still reaches Tao's synthetic WM_NCLBUTTONDOWN (HTCAPTION), and the
        // widget menu is a separate native popup.
        unsafe {
            for index in [GWL_STYLE, GWL_EXSTYLE] {
                let current = GetWindowLongW(hwnd, index) as u32;
                let frameless = frameless_style(index, current);
                // If bits were cleared, the old style returned by a successful write is nonzero.
                if frameless != current && SetWindowLongW(hwnd, index, frameless as i32) == 0 {
                    return false;
                }
            }
            if SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED
                    | SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOZORDER
                    | SWP_NOACTIVATE
                    | SWP_NOREDRAW,
            )
            .is_err()
            {
                return false;
            }
        }
        repaint_widget(hwnd);
        true
    }

    enum CornerMethod {
        Dwm,
        Region,
    }

    pub struct WidgetCorners {
        method: Option<CornerMethod>,
        geometry: Mutex<Option<(i32, i32, f64)>>,
        pub observes_backdrop_events: bool,
    }

    impl WidgetCorners {
        pub fn prepare_hidden(
            hwnd: HWND,
            backdrop_changed: impl Fn(BackdropEvent) + 'static,
        ) -> Self {
            let build = windows_build();
            let subclass = Rc::new(WidgetSubclass {
                region: (1..WIN11).contains(&build),
                backdrop_changed: Box::new(backdrop_changed),
                notifying: Cell::new(false),
                power: Cell::new(None),
            });
            let data = Rc::into_raw(Rc::clone(&subclass));
            let installed = unsafe {
                !IsWindowVisible(hwnd).as_bool()
                    && SetWindowSubclass(hwnd, Some(region_frame_proc), 0, data as usize).as_bool()
            };
            if installed {
                let power = unsafe {
                    RegisterPowerSettingNotification(
                        hwnd.into(),
                        &GUID_POWER_SAVING_STATUS,
                        DEVICE_NOTIFY_WINDOW_HANDLE,
                    )
                };
                subclass.power.set(power.ok());
            } else {
                drop(unsafe { Rc::from_raw(data) });
                log::warn!("Could not subscribe to widget display settings");
            }
            let method = match build {
                0 => None,
                // Keep the styles that let DWM round the undecorated Win11 widget.
                WIN11.. => Some(CornerMethod::Dwm),
                _ if installed && prepare_region_frame(hwnd) => Some(CornerMethod::Region),
                _ => {
                    log::warn!("Could not remove the native widget frame for rounded corners");
                    None
                }
            };
            Self {
                method,
                geometry: Mutex::default(),
                observes_backdrop_events: installed,
            }
        }

        pub fn apply(&self, hwnd: HWND, scale_factor: f64) {
            let Some(method) = &self.method else {
                return;
            };
            let mut rect = RECT::default();
            // The native region uses outer window coordinates in physical pixels.
            if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
                return;
            }
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            if width <= 0 || height <= 0 {
                return;
            }
            let Ok(mut previous) = self.geometry.lock() else {
                return;
            };
            let geometry = (width, height, scale_factor);
            if *previous == Some(geometry) {
                return;
            }
            // SetWindowRgn can emit window messages. Record the geometry before calling it.
            *previous = Some(geometry);
            drop(previous);

            if matches!(method, CornerMethod::Dwm) {
                // DWM controls the actual radius on Windows 11.
                let preference = DWMWCP_ROUND;
                let result = unsafe {
                    DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_WINDOW_CORNER_PREFERENCE,
                        std::ptr::from_ref(&preference).cast(),
                        std::mem::size_of_val(&preference) as u32,
                    )
                };
                if result.is_err() {
                    log::warn!("Could not request rounded widget corners");
                }
            } else {
                let region = widget_region(width, height, scale_factor);
                unsafe {
                    if region.is_invalid() {
                        log::warn!("Could not create the rounded widget region");
                    } else if SetWindowRgn(hwnd, Some(region), false) == 0 {
                        // Windows takes ownership only when SetWindowRgn succeeds.
                        let _ = DeleteObject(region.into());
                        log::warn!("Could not apply the rounded widget region");
                    } else {
                        repaint_widget(hwnd);
                    }
                }
            }
        }
    }

    fn widget_region(width: i32, height: i32, scale_factor: f64) -> HRGN {
        let diameter = (24.0 * scale_factor).round() as i32;
        // GDI leaves the last row and column out of this rounded region.
        unsafe { CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter) }
    }

    // Tauri exposes the webview2-com controller. This is the stable COM ABI for
    // the one extension interface we need without another direct dependency.
    // The WebView2 SDK puts the 119 inherited slots before the property getter/setter.
    #[derive(Clone)]
    #[repr(transparent)]
    struct MemoryUsageTarget(windows::core::IUnknown);

    // The queried COM pointer implements the SDK interface identified by this IID.
    unsafe impl windows::core::Interface for MemoryUsageTarget {
        type Vtable = MemoryUsageTargetVtable;
        const IID: windows::core::GUID =
            windows::core::GUID::from_u128(0x6921f954_79b0_437f_a997_c85811897c68);
    }

    #[repr(C)]
    struct MemoryUsageTargetVtable {
        inherited: [usize; 119],
        get: unsafe extern "system" fn(*mut std::ffi::c_void, *mut i32) -> windows::core::HRESULT,
        set: unsafe extern "system" fn(*mut std::ffi::c_void, i32) -> windows::core::HRESULT,
    }

    pub fn webview_memory_target<R: Runtime>(window: &WebviewWindow<R>, low: bool) {
        use windows::core::Interface;
        let _ = window.with_webview(move |view| {
            // All COM handles are acquired and dropped on the webview thread. Older runtimes
            // return E_NOINTERFACE for this optional query.
            let result = unsafe {
                view.controller().CoreWebView2().and_then(|webview| {
                    let target: MemoryUsageTarget = webview.cast()?;
                    let level = i32::from(low);
                    (target.vtable().set)(target.as_raw(), level).ok()
                })
            };
            if result.is_err_and(|error| error.code() != windows::Win32::Foundation::E_NOINTERFACE)
            {
                log::debug!("Could not set WebView2 memory usage target");
            }
        });
    }

    fn cloaked(hwnd: HWND) -> bool {
        use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
        let mut flags = 0_u32;
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                std::ptr::from_mut(&mut flags).cast(),
                size_of::<u32>() as u32,
            )
            .is_ok()
                && flags != 0
        }
    }

    pub fn is_occluded(hwnd: HWND) -> bool {
        use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
        use windows::Win32::UI::WindowsAndMessaging::{GetWindow, GW_HWNDPREV, WS_EX_LAYERED};

        // Only use a definite cover. A simple focus loss or partial overlap is insufficient.
        if cloaked(hwnd) {
            return true;
        }
        let frame = |hwnd| {
            let mut rect = RECT::default();
            unsafe {
                DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    std::ptr::from_mut(&mut rect).cast(),
                    size_of::<RECT>() as u32,
                )
            }
            .ok()
            .map(|()| rect)
        };
        unsafe {
            let foreground = GetForegroundWindow();
            if foreground.is_invalid()
                || foreground == hwnd
                || !IsWindowVisible(foreground).as_bool()
                || IsIconic(foreground).as_bool()
                || GetWindowLongW(foreground, GWL_EXSTYLE) as u32 & WS_EX_LAYERED.0 != 0
                || cloaked(foreground)
            {
                return false;
            }
            let (Some(target), Some(cover)) = (frame(hwnd), frame(foreground)) else {
                return false;
            };
            if cover.left > target.left
                || cover.top > target.top
                || cover.right < target.right
                || cover.bottom < target.bottom
            {
                return false;
            }
            let mut above = hwnd;
            while let Ok(next) = GetWindow(above, GW_HWNDPREV) {
                if next == foreground {
                    return true;
                }
                if next == hwnd {
                    break;
                }
                above = next;
            }
        }
        false
    }

    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};

    struct WindowWatch {
        hooks: Vec<HWINEVENTHOOK>,
        notify: Rc<dyn Fn()>,
    }

    impl Drop for WindowWatch {
        fn drop(&mut self) {
            for hook in &self.hooks {
                let _ = unsafe { UnhookWinEvent(*hook) };
            }
        }
    }

    thread_local! {
        static WINDOW_WATCH: RefCell<Option<WindowWatch>> = const { RefCell::new(None) };
    }

    pub fn watch_window_changes(enabled: bool, notify: impl Fn() + 'static) {
        use windows::Win32::UI::WindowsAndMessaging::{
            EVENT_OBJECT_CLOAKED, EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE,
            EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, WINEVENT_OUTOFCONTEXT,
        };
        WINDOW_WATCH.with(|watch| {
            let mut watch = watch.borrow_mut();
            if !enabled {
                watch.take();
            } else if watch.is_none() {
                let hooks = [
                    (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                    (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
                    (EVENT_OBJECT_SHOW, EVENT_OBJECT_HIDE),
                    (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
                    (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
                ]
                .into_iter()
                .map(|(first, last)| unsafe {
                    SetWinEventHook(
                        first,
                        last,
                        None,
                        Some(window_changed),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    )
                })
                .filter(|hook| !hook.is_invalid())
                .collect();
                *watch = Some(WindowWatch {
                    hooks,
                    notify: Rc::new(notify),
                });
            }
        });
    }

    unsafe extern "system" fn window_changed(
        _: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        object: i32,
        child: i32,
        _: u32,
        _: u32,
    ) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetAncestor, CHILDID_SELF, EVENT_OBJECT_LOCATIONCHANGE, GA_ROOT, OBJID_WINDOW,
        };
        if hwnd.is_invalid()
            || object != OBJID_WINDOW.0
            || child != CHILDID_SELF as i32
            || hwnd != unsafe { GetAncestor(hwnd, GA_ROOT) }
            || (event == EVENT_OBJECT_LOCATIONCHANGE && hwnd != unsafe { GetForegroundWindow() })
        {
            return;
        }
        let notify = WINDOW_WATCH.try_with(|watch| {
            watch
                .borrow()
                .as_ref()
                .map(|watch| Rc::clone(&watch.notify))
        });
        if let Ok(Some(notify)) = notify {
            notify();
        }
    }

    pub fn modifiers() -> Modifiers {
        let mut held = Modifiers::empty();
        for (key, modifier) in [
            (VK_CONTROL, Modifiers::CONTROL),
            (VK_SHIFT, Modifiers::SHIFT),
            (VK_MENU, Modifiers::ALT),
            (VK_LWIN, Modifiers::SUPER),
            (VK_RWIN, Modifiers::SUPER),
        ] {
            // The sign bit describes the current key state.
            if unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0 {
                held |= modifier;
            }
        }
        held
    }

    pub fn fullscreen() -> bool {
        // These queries copy metadata into local buffers and do not retain another app's HWND.
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_invalid() || hwnd == GetShellWindow() || IsIconic(hwnd).as_bool() {
                return false;
            }
            let mut class = [0u16; 64];
            let length = GetClassNameW(hwnd, &mut class).max(0) as usize;
            if matches!(
                String::from_utf16_lossy(&class[..length]).as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
            ) {
                return false;
            }
            let mut rect = RECT::default();
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if monitor.is_invalid()
                || !GetMonitorInfoW(monitor, &mut info).as_bool()
                || GetWindowRect(hwnd, &mut rect).is_err()
            {
                return false;
            }
            let bounds = info.rcMonitor;
            rect.left <= bounds.left
                && rect.top <= bounds.top
                && rect.right >= bounds.right
                && rect.bottom >= bounds.bottom
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::Graphics::Gdi::PtInRegion;
        use windows::Win32::UI::WindowsAndMessaging::{
            WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
            WS_VISIBLE,
        };

        #[test]
        fn widget_erase_matches_the_card_until_glass_is_visible() {
            let light = Color(248, 249, 251, 255);
            let dark = Color(30, 37, 44, 255);
            for (theme, system_light, expected) in [
                (ThemePref::Light, true, light),
                (ThemePref::Light, false, light),
                (ThemePref::Dark, true, dark),
                (ThemePref::Dark, false, dark),
                (ThemePref::System, true, light),
                (ThemePref::System, false, dark),
            ] {
                let card = card_color(theme, system_light);
                assert_eq!(widget_surface_color(Backdrop::None, true, card), expected);
                for glass in [Backdrop::Blur, Backdrop::Acrylic, Backdrop::Mica] {
                    assert_eq!(widget_surface_color(glass, false, card), expected);
                    assert_eq!(widget_surface_color(glass, true, card), Color(0, 0, 0, 0));
                }
            }
        }

        #[test]
        fn widget_native_events_reapply_only_glass() {
            let empty = SET_WINDOW_POS_FLAGS::default();
            for (message, flags, expected) in [
                (WM_WINDOWPOSCHANGED, SWP_SHOWWINDOW, BackdropEvent::Show),
                (WM_DISPLAYCHANGE, empty, BackdropEvent::Display),
                (WM_DPICHANGED, empty, BackdropEvent::Dpi),
                (WM_SETTINGCHANGE, empty, BackdropEvent::Settings),
                (WM_POWERBROADCAST, empty, BackdropEvent::Settings),
                (WM_WINDOWPOSCHANGED, SWP_HIDEWINDOW, BackdropEvent::Hide),
            ] {
                let event = backdrop_event(message, flags).unwrap();
                assert_eq!(event, expected);
                for mode in [
                    Backdrop::None,
                    Backdrop::Blur,
                    Backdrop::Acrylic,
                    Backdrop::Mica,
                ] {
                    let called = Cell::new(None);
                    let active = refresh_backdrop(
                        mode,
                        mode,
                        event,
                        |effect| {
                            assert_eq!(called.replace(Some(effect)), None);
                            true
                        },
                        |_| panic!("unchanged settings must preserve the selected effect"),
                    );
                    assert_eq!(active, mode);
                    let expected_call =
                        (mode != Backdrop::None && event != BackdropEvent::Hide).then_some(mode);
                    assert_eq!(called.get(), expected_call);
                }
            }
            assert_eq!(backdrop_event(WM_WINDOWPOSCHANGED, SWP_FRAMECHANGED), None);
        }

        #[test]
        fn rejected_accent_restoration_uses_the_opaque_surface() {
            let active = refresh_backdrop(
                Backdrop::Blur,
                Backdrop::Blur,
                BackdropEvent::Dpi,
                |_| false,
                |_| panic!("restoring an accent must not switch effects"),
            );
            let card = card_color(ThemePref::Dark, true);
            assert_eq!(active, Backdrop::None);
            assert_eq!(widget_surface_color(active, true, card), card);
        }
        #[test]
        fn removes_native_caption_frame_and_system_buttons() {
            let kept = (WS_CLIPSIBLINGS | WS_VISIBLE).0;
            let proposed = kept
                | (WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX).0;
            assert_eq!(frameless_style(GWL_STYLE, proposed), kept);
            assert_eq!(frameless_style(GWL_STYLE, kept), kept);
        }

        #[test]
        fn preserves_click_through_topmost_and_no_activate_styles() {
            let kept = (WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE).0;
            assert_eq!(
                frameless_style(GWL_EXSTYLE, kept | WS_EX_WINDOWEDGE.0),
                kept
            );
        }

        #[test]
        fn selects_the_backdrop_by_windows_build() {
            for (build, expected) in [
                (0, Backdrop::None),
                (17762, Backdrop::None),
                (17763, Backdrop::Blur),
                (18362, Backdrop::Blur),
                (19045, Backdrop::Blur),
                (22000, Backdrop::Blur),
                (22620, Backdrop::Blur),
                (22621, Backdrop::Acrylic),
                (22631, Backdrop::Acrylic),
                (26100, Backdrop::Acrylic),
            ] {
                assert_eq!(backdrop_for_build(build), expected, "Windows build {build}");
            }
        }

        #[test]
        fn display_settings_override_native_effects() {
            for settings in [
                DisplaySettings {
                    transparency: Some(0),
                    ..Default::default()
                },
                DisplaySettings {
                    battery_saver: true,
                    ..Default::default()
                },
                DisplaySettings {
                    high_contrast: true,
                    ..Default::default()
                },
            ] {
                for build in [19045, 22621] {
                    assert_eq!(settings.backdrop(build).0, Backdrop::None);
                }
            }
            for transparency in [None, Some(1)] {
                let settings = DisplaySettings {
                    transparency,
                    ..Default::default()
                };
                assert_eq!(settings.backdrop(19045).0, Backdrop::Blur);
                assert_eq!(settings.backdrop(22621).0, Backdrop::Acrylic);
            }
        }

        #[test]
        fn recognizes_only_relevant_display_setting_notifications() {
            let transparency = LPARAM(w!("ImmersiveColorSet").as_ptr() as isize);
            let unrelated = LPARAM(w!("Environment").as_ptr() as isize);
            let saver = POWERBROADCAST_SETTING {
                PowerSetting: GUID_POWER_SAVING_STATUS,
                ..Default::default()
            };
            let power = LPARAM(std::ptr::from_ref(&saver) as isize);
            unsafe {
                assert!(display_settings_changed(
                    WM_SETTINGCHANGE,
                    WPARAM(0),
                    transparency
                ));
                assert!(display_settings_changed(
                    WM_SETTINGCHANGE,
                    WPARAM(SPI_SETHIGHCONTRAST.0 as usize),
                    LPARAM(0)
                ));
                assert!(!display_settings_changed(
                    WM_SETTINGCHANGE,
                    WPARAM(0),
                    unrelated
                ));
                assert!(display_settings_changed(
                    WM_POWERBROADCAST,
                    WPARAM(PBT_POWERSETTINGCHANGE as usize),
                    power
                ));
                assert!(!display_settings_changed(
                    WM_POWERBROADCAST,
                    WPARAM(0),
                    power
                ));
            }
        }

        #[test]
        fn rounded_region_keeps_the_last_pixel_of_each_straight_edge() {
            let (width, height) = (400, 210);
            let region = widget_region(width, height, 1.25);
            assert!(!region.is_invalid());
            let contains = |x, y| unsafe { PtInRegion(region, x, y).as_bool() };
            let edges = [
                contains(width - 1, height / 2),
                contains(width / 2, height - 1),
            ];
            let outside = [
                contains(width, height / 2),
                contains(width / 2, height),
                contains(0, 0),
                contains(width - 1, height - 1),
            ];
            assert!(unsafe { DeleteObject(region.into()).as_bool() });
            assert_eq!(edges, [true; 2]);
            assert_eq!(outside, [false; 4]);
        }
    }
}

#[cfg(target_os = "macos")]
mod native {
    use super::*;
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::{dictionary::CFDictionary, number::CFNumber, string::CFString};
    use core_graphics::display::CGDisplay;
    use core_graphics::geometry::CGRect;
    use core_graphics::window::{
        kCGWindowListExcludeDesktopElements, kCGWindowListOptionOnScreenOnly,
    };
    use objc2_app_kit::NSWorkspace;
    use objc2_core_graphics::{CGEventFlags, CGEventSource, CGEventSourceStateID};

    pub fn widget_backdrop_choice() -> (Backdrop, &'static str) {
        if NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency() {
            (Backdrop::None, "reduce transparency on")
        } else {
            (Backdrop::Vibrancy, "reduce transparency off")
        }
    }

    pub fn apply_widget_backdrop<R: Runtime>(
        window: &WebviewWindow<R>,
        _active: Backdrop,
        desired: Backdrop,
    ) -> Backdrop {
        if desired == Backdrop::Vibrancy
            && window_vibrancy::apply_vibrancy(
                window,
                window_vibrancy::NSVisualEffectMaterial::HudWindow,
                None,
                None,
            )
            .is_ok()
        {
            Backdrop::Vibrancy
        } else {
            Backdrop::None
        }
    }

    // Watch workspace notifications only while a fullscreen app suppresses the widget.
    // NSWorkspace posts workspace changes on the application run loop.
    mod workspace_watch {
        use super::NSWorkspace;
        use objc2_app_kit::{
            NSWorkspaceActiveSpaceDidChangeNotification,
            NSWorkspaceDidActivateApplicationNotification,
        };
        use std::cell::RefCell;
        use std::ffi::{c_char, c_void};
        use std::rc::Rc;
        use std::sync::OnceLock;

        type Obj = *mut c_void;

        #[link(name = "objc")]
        extern "C" {
            fn objc_getClass(name: *const c_char) -> Obj;
            fn objc_allocateClassPair(parent: Obj, name: *const c_char, extra: usize) -> Obj;
            fn objc_registerClassPair(class: Obj);
            fn class_addMethod(
                class: Obj,
                selector: Obj,
                implementation: extern "C" fn(Obj, Obj, Obj),
                types: *const c_char,
            ) -> bool;
            fn sel_registerName(name: *const c_char) -> Obj;
            fn objc_msgSend();
        }

        struct Observer {
            object: Obj,
            notify: Rc<dyn Fn()>,
        }

        thread_local! {
            static WATCH: RefCell<Option<Observer>> = const { RefCell::new(None) };
        }

        extern "C" fn changed(_: Obj, _: Obj, _: Obj) {
            if let Ok(Some(notify)) = WATCH.try_with(|watch| {
                watch
                    .borrow()
                    .as_ref()
                    .map(|observer| Rc::clone(&observer.notify))
            }) {
                notify();
            }
        }

        pub fn set(enabled: bool, notify: impl Fn() + 'static) {
            WATCH.with(|watch| {
                let mut watch = watch.borrow_mut();
                if enabled == watch.is_some() {
                    return;
                }
                let center = NSWorkspace::sharedWorkspace().notificationCenter();
                let center = std::ptr::from_ref(&*center).cast_mut().cast();
                // These message signatures match NSObject and NSNotificationCenter.
                unsafe {
                    if let Some(observer) = watch.take() {
                        let remove: unsafe extern "C" fn(Obj, Obj, Obj) =
                            std::mem::transmute(objc_msgSend as *const ());
                        remove(
                            center,
                            sel_registerName(c"removeObserver:".as_ptr()),
                            observer.object,
                        );
                        let release: unsafe extern "C" fn(Obj, Obj) =
                            std::mem::transmute(objc_msgSend as *const ());
                        release(observer.object, sel_registerName(c"release".as_ptr()));
                        return;
                    }
                    static CLASS: OnceLock<usize> = OnceLock::new();
                    let selector = sel_registerName(c"tokencupWorkspaceChanged:".as_ptr());
                    let class = *CLASS.get_or_init(|| {
                        let parent = objc_getClass(c"NSObject".as_ptr());
                        let class = objc_allocateClassPair(
                            parent,
                            c"TokencupWorkspaceObserver".as_ptr(),
                            0,
                        );
                        if !class.is_null()
                            && class_addMethod(class, selector, changed, c"v@:@".as_ptr())
                        {
                            objc_registerClassPair(class);
                            class as usize
                        } else {
                            0
                        }
                    }) as Obj;
                    if class.is_null() {
                        return;
                    }
                    let new: unsafe extern "C" fn(Obj, Obj) -> Obj =
                        std::mem::transmute(objc_msgSend as *const ());
                    let observer = new(class, sel_registerName(c"new".as_ptr()));
                    if observer.is_null() {
                        return;
                    }
                    let add: unsafe extern "C" fn(Obj, Obj, Obj, Obj, Obj, Obj) =
                        std::mem::transmute(objc_msgSend as *const ());
                    for name in [
                        NSWorkspaceActiveSpaceDidChangeNotification,
                        NSWorkspaceDidActivateApplicationNotification,
                    ] {
                        add(
                            center,
                            sel_registerName(c"addObserver:selector:name:object:".as_ptr()),
                            observer,
                            selector,
                            std::ptr::from_ref(name).cast_mut().cast(),
                            std::ptr::null_mut(),
                        );
                    }
                    *watch = Some(Observer {
                        object: observer,
                        notify: Rc::new(notify),
                    });
                }
            });
        }
    }

    pub use workspace_watch::set as watch_window_changes;

    pub fn modifiers() -> Modifiers {
        let flags = CGEventSource::flags_state(CGEventSourceStateID::CombinedSessionState);
        let mut held = Modifiers::empty();
        for (flag, modifier) in [
            (CGEventFlags::MaskControl, Modifiers::CONTROL),
            (CGEventFlags::MaskShift, Modifiers::SHIFT),
            (CGEventFlags::MaskAlternate, Modifiers::ALT),
            (CGEventFlags::MaskCommand, Modifiers::SUPER),
        ] {
            if flags.contains(flag) {
                held |= modifier;
            }
        }
        held
    }

    pub fn fullscreen() -> bool {
        let Some(front) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
            return false;
        };
        let pid = i64::from(front.processIdentifier());
        if pid <= 0 {
            return false;
        }
        let Ok(displays) = CGDisplay::active_displays() else {
            return false;
        };
        let screens: Vec<_> = displays
            .into_iter()
            .map(|id| CGDisplay::new(id).bounds())
            .collect();
        let Some(windows) = CGDisplay::window_list_info(
            kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
            None,
        ) else {
            return false;
        };
        let owner = CFString::new("kCGWindowOwnerPID");
        let layer = CFString::new("kCGWindowLayer");
        let bounds = CFString::new("kCGWindowBounds");
        windows.iter().any(|item| {
            // The array returned by CoreGraphics owns the borrowed property list entries.
            let value = unsafe { CFType::wrap_under_get_rule(*item) };
            let Some(window) = value.downcast::<CFDictionary>() else {
                return false;
            };
            let number = |key: &CFString| {
                let value = window.find(key.as_CFTypeRef())?;
                unsafe { CFType::wrap_under_get_rule(*value) }
                    .downcast::<CFNumber>()?
                    .to_i64()
            };
            if number(&owner) != Some(pid) || number(&layer) != Some(0) {
                return false;
            }
            let Some(value) = window.find(bounds.as_CFTypeRef()) else {
                return false;
            };
            let Some(rect) = (unsafe { CFType::wrap_under_get_rule(*value) })
                .downcast::<CFDictionary>()
                .and_then(|dict| CGRect::from_dict_representation(&dict))
            else {
                return false;
            };
            screens.iter().any(|screen| {
                (rect.origin.x - screen.origin.x).abs() <= 1.0
                    && (rect.origin.y - screen.origin.y).abs() <= 1.0
                    && (rect.size.width - screen.size.width).abs() <= 1.0
                    && (rect.size.height - screen.size.height).abs() <= 1.0
            })
        })
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod native {
    use super::*;

    pub fn modifiers() -> Modifiers {
        Modifiers::empty()
    }
    pub fn fullscreen() -> bool {
        false
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub use native::widget_backdrop_choice;
#[cfg(target_os = "macos")]
pub use native::{apply_widget_backdrop, watch_window_changes};
#[cfg(windows)]
pub use native::{
    change_widget_backdrop, is_occluded, refresh_widget_backdrop, watch_window_changes,
    webview_memory_target, widget_card_color, widget_surface_color, BackdropEvent, WidgetCorners,
};
pub use native::{fullscreen, modifiers};
