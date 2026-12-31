//! Crop & Lock Mini-PiP: select any region of a window and float it either as a true interactive
//! reparented viewport (full mouse/keyboard control) or a live always-on-top DWM thumbnail.
use smooth_core::color::Color;
use smooth_core::config::{Crop, CropMode};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::MK_CONTROL;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Integer screen or source-pixel rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RectI {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectI {
    pub(crate) fn w(self) -> i32 {
        (self.right - self.left).max(0)
    }
    pub(crate) fn h(self) -> i32 {
        (self.bottom - self.top).max(0)
    }
    pub(crate) fn normalized(self) -> RectI {
        RectI { left: self.left.min(self.right), top: self.top.min(self.bottom), right: self.left.max(self.right), bottom: self.top.max(self.bottom) }
    }
    fn from_win(r: RECT) -> RectI {
        RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
    }
    fn to_win(self) -> RECT {
        RECT { left: self.left, top: self.top, right: self.right, bottom: self.bottom }
    }
}

/// Map a screen selection rectangle into DWM thumbnail source coordinates.
/// Returns `None` if the clamped region is smaller than 16×16.
pub(crate) fn compute_source_crop(sel: RectI, win_rect: RectI, src_size: (i32, i32)) -> Option<RectI> {
    let sel = sel.normalized();
    let (ww, wh) = (win_rect.w(), win_rect.h());
    let (sw, sh) = src_size;
    if ww <= 0 || wh <= 0 || sw < 16 || sh < 16 {
        return None;
    }
    let sx = sw as f32 / ww as f32;
    let sy = sh as f32 / wh as f32;
    let left = (((sel.left - win_rect.left) as f32) * sx).round() as i32;
    let top = (((sel.top - win_rect.top) as f32) * sy).round() as i32;
    let right = (((sel.right - win_rect.left) as f32) * sx).round() as i32;
    let bottom = (((sel.bottom - win_rect.top) as f32) * sy).round() as i32;
    let clamped = RectI { left: left.clamp(0, sw), top: top.clamp(0, sh), right: right.clamp(0, sw), bottom: bottom.clamp(0, sh) };
    (clamped.w() >= 16 && clamped.h() >= 16).then_some(clamped)
}

/// Lock the aspect ratio of the thumbnail content area (`w` × `(h - header_h)`) while resizing from `edge`.
pub(crate) fn lock_aspect(edge: u32, r: RectI, aspect: f32, header_h: i32, min_w: i32, min_h: i32) -> RectI {
    let aspect = aspect.max(0.05);
    let min_w = min_w.max(64);
    let min_content_h = (min_h - header_h).max(32);
    let by_w = |w: i32| {
        let w = w.max(min_w);
        let ch = ((w as f32) / aspect).round() as i32;
        if ch < min_content_h {
            let nw = ((min_content_h as f32) * aspect).round() as i32;
            (nw.max(min_w), min_content_h + header_h)
        } else {
            (w, ch + header_h)
        }
    };
    let by_h = |h: i32| {
        let ch = (h - header_h).max(min_content_h);
        let w = ((ch as f32) * aspect).round() as i32;
        if w < min_w {
            let nch = ((min_w as f32) / aspect).round() as i32;
            (min_w, nch.max(min_content_h) + header_h)
        } else {
            (w, ch + header_h)
        }
    };
    let mut out = r;
    match edge {
        WMSZ_LEFT => {
            let (nw, nh) = by_w(r.w());
            out.left = r.right - nw;
            out.bottom = r.top + nh;
        }
        WMSZ_RIGHT => {
            let (nw, nh) = by_w(r.w());
            out.right = r.left + nw;
            out.bottom = r.top + nh;
        }
        WMSZ_TOP => {
            let (nw, nh) = by_h(r.h());
            out.top = r.bottom - nh;
            out.right = r.left + nw;
        }
        WMSZ_BOTTOM => {
            let (nw, nh) = by_h(r.h());
            out.bottom = r.top + nh;
            out.right = r.left + nw;
        }
        WMSZ_TOPLEFT => {
            let (nw, nh) = by_w(r.w());
            out.left = r.right - nw;
            out.top = r.bottom - nh;
        }
        WMSZ_TOPRIGHT => {
            let (nw, nh) = by_w(r.w());
            out.right = r.left + nw;
            out.top = r.bottom - nh;
        }
        WMSZ_BOTTOMLEFT => {
            let (nw, nh) = by_w(r.w());
            out.left = r.right - nw;
            out.bottom = r.top + nh;
        }
        WMSZ_BOTTOMRIGHT => {
            let (nw, nh) = by_w(r.w());
            out.right = r.left + nw;
            out.bottom = r.top + nh;
        }
        _ => {}
    }
    out
}

/// Zoom a Mini-PiP window rect by ±10% around its center while preserving aspect ratio.
pub(crate) fn zoom_rect(r: RectI, delta: i32, aspect: f32, header_h: i32) -> RectI {
    let aspect = aspect.max(0.05);
    let factor = if delta > 0 { 1.1 } else { 0.9 };
    let nw = ((r.w() as f32 * factor).round() as i32).clamp(160, 1400);
    let nch = ((nw as f32 / aspect).round() as i32).max(40);
    let nh = nch + header_h;
    let cx = (r.left + r.right) / 2;
    let cy = (r.top + r.bottom) / 2;
    RectI { left: cx - nw / 2, top: cy - nh / 2, right: cx - nw / 2 + nw, bottom: cy - nh / 2 + nh }
}

static SELECTING: AtomicBool = AtomicBool::new(false);
static ACTIVE_PIPS: Mutex<Vec<isize>> = Mutex::new(Vec::new());

const HEADER_BASE: i32 = 28;
const BTN_W_BASE: i32 = 28;
const MODE_W_BASE: i32 = 42;
const TIMER_CHECK: usize = 1;
const MIN_PIP_W: i32 = 160;
const MIN_PIP_H: i32 = 84;
const OPACITIES: [u8; 4] = [255, 217, 166, 115];

const CMD_MODE: usize = 1;
const CMD_FOCUS: usize = 2;
const CMD_OP_100: usize = 3;
const CMD_OP_80: usize = 4;
const CMD_OP_60: usize = 5;
const CMD_OP_40: usize = 6;
const CMD_RESET: usize = 7;
const CMD_CLOSE: usize = 8;

fn color_ref(c: Color) -> COLORREF {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    COLORREF(q(c.r) | (q(c.g) << 8) | (q(c.b) << 16))
}
fn bgra(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let pm = |v: u8| ((v as u32 * a as u32 + 127) / 255) as u8;
    ((a as u32) << 24) | ((pm(r) as u32) << 16) | ((pm(g) as u32) << 8) | pm(b) as u32
}
fn dpi_scale(hwnd: HWND) -> f32 {
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 {
            1.0
        } else {
            dpi as f32 / 96.0
        }
    }
}
fn win_rect_of(hwnd: HWND) -> Option<RectI> {
    unsafe {
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        Some(RectI::from_win(r))
    }
}
fn focus_window(source: HWND) {
    unsafe {
        if IsWindow(Some(source)).as_bool() {
            if IsIconic(source).as_bool() {
                let _ = ShowWindow(source, SW_RESTORE);
            }
            let _ = SetForegroundWindow(source);
        }
    }
}
fn window_title(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 256];
        let n = GetWindowTextW(hwnd, &mut buf) as usize;
        if n == 0 {
            "Mini-PiP".into()
        } else {
            String::from_utf16_lossy(&buf[..n])
        }
    }
}
fn window_class(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut buf) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}
fn make_font(height: i32, weight: i32, name: PCWSTR) -> HFONT {
    unsafe { CreateFontW(height, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, name) }
}
fn alpha_from_percent(pct: u8) -> u8 {
    ((pct.clamp(Crop::OPACITY_MIN, Crop::OPACITY_MAX) as f32 / 100.0) * 255.0).round() as u8
}

/// Close every active Mini-PiP window and wait briefly so reparented windows restore cleanly before exit.
pub fn close_all() {
    let list = match ACTIVE_PIPS.lock() {
        Ok(g) => g.clone(),
        Err(_) => return,
    };
    if list.is_empty() {
        return;
    }
    for h in list {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(400) {
        let empty = ACTIVE_PIPS.lock().map_or(true, |g| g.is_empty());
        if empty {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Start an interactive drag-to-crop selector overlay.
pub fn start(target: Option<isize>, accent: Color, cfg: Crop) {
    if SELECTING.compare_exchange(false, true, SeqCst, SeqCst).is_err() {
        return;
    }
    smooth_platform::util::thread("crop-select", move || {
        select_region(target, accent, cfg);
        SELECTING.store(false, SeqCst);
    });
}

// ---------------------------------------------------------------------------
// Interactive full-desktop region selector
// ---------------------------------------------------------------------------

struct Canvas<'a> {
    buf: &'a mut [u32],
    w: i32,
    h: i32,
}

impl Canvas<'_> {
    fn fill(&mut self, r: RectI, px: u32) {
        let (x0, x1) = (r.left.clamp(0, self.w), r.right.clamp(0, self.w));
        let (y0, y1) = (r.top.clamp(0, self.h), r.bottom.clamp(0, self.h));
        for y in y0..y1 {
            let row = (y * self.w) as usize;
            for x in x0..x1 {
                self.buf[row + x as usize] = px;
            }
        }
    }
    fn pill_label(&mut self, dc: HDC, r: RectI, scale: f32, text: &str, border_px: u32) {
        let pill = bgra(18, 22, 32, 232);
        self.fill(r, pill);
        self.fill(RectI { bottom: r.top + 1, ..r }, border_px);
        self.fill(RectI { top: r.bottom - 1, ..r }, border_px);
        self.fill(RectI { right: r.left + 1, ..r }, border_px);
        self.fill(RectI { left: r.right - 1, ..r }, border_px);
        unsafe {
            let font = make_font(-(13.0 * scale).round() as i32, 600, w!("Segoe UI"));
            let old_font = SelectObject(dc, font.into());
            let old_mode = SetBkMode(dc, TRANSPARENT);
            let old_col = SetTextColor(dc, COLORREF(0x00F4F6FA));
            let mut tr = RECT { left: r.left + 8, top: r.top, right: r.right - 8, bottom: r.bottom };
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            DrawTextW(dc, &mut wide, &mut tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            SetTextColor(dc, old_col);
            SetBkMode(dc, BACKGROUND_MODE(old_mode as u32));
            let _ = SelectObject(dc, old_font);
            let _ = DeleteObject(font.into());
            // GDI DrawTextW zeroes the alpha byte of touched pixels; restore opaque alpha inside the pill.
            let (x0, x1) = (r.left.clamp(0, self.w), r.right.clamp(0, self.w));
            let (y0, y1) = (r.top.clamp(0, self.h), r.bottom.clamp(0, self.h));
            for row_y in y0..y1 {
                let row = (row_y * self.w) as usize;
                for px_x in x0..x1 {
                    let p = &mut self.buf[row + px_x as usize];
                    *p = (*p & 0x00FF_FFFF) | 0xE800_0000;
                }
            }
        }
    }
}

struct SelectState {
    mode: CropMode,
    accent: Color,
    origin: (i32, i32),
    size: (i32, i32),
    dragging: bool,
    start: (i32, i32),
    curr: (i32, i32),
    result: Option<(RectI, CropMode)>,
    mem_dc: HDC,
    dib: HBITMAP,
    old_bmp: HGDIOBJ,
    pixels: *mut u32,
}

thread_local! {
    static SELECT: RefCell<Option<SelectState>> = const { RefCell::new(None) };
}

fn select_region(target: Option<isize>, accent: Color, cfg: Crop) {
    unsafe {
        if let Some(h) = target {
            focus_window(HWND(h as _));
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("AimbarCropSelect");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(select_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: vw,
                biHeight: -vh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let dib = match CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(b) => b,
            Err(_) => {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                return;
            }
        };
        let old_bmp = SelectObject(mem_dc, dib.into());
        ReleaseDC(None, screen_dc);

        SELECT.with(|cell| {
            *cell.borrow_mut() = Some(SelectState {
                mode: cfg.mode,
                accent,
                origin: (vx, vy),
                size: (vw, vh),
                dragging: false,
                start: (0, 0),
                curr: (0, 0),
                result: None,
                mem_dc,
                dib,
                old_bmp,
                pixels: bits as *mut u32,
            });
        });

        let hwnd = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED, class, w!("Crop & Lock"), WS_POPUP, vx, vy, vw, vh, None, None, Some(hinst.into()), None);
        let Ok(hwnd) = hwnd else {
            cleanup_select();
            return;
        };
        paint_select(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let res = SELECT.with(|cell| cell.borrow_mut().as_mut().and_then(|s| s.result.take()));
        cleanup_select();

        if let Some((sel, mode)) = res {
            if sel.w() >= 24 && sel.h() >= 24 {
                if let Some(source) = resolve_source(target, sel) {
                    let src_raw = source.0 as isize;
                    let pip_cfg = Crop { mode, ..cfg };
                    smooth_platform::util::thread("aimbar-pip", move || {
                        run_pip(HWND(src_raw as _), sel, accent, pip_cfg);
                    });
                }
            }
        }
    }
}

fn cleanup_select() {
    SELECT.with(|cell| {
        if let Some(s) = cell.borrow_mut().take() {
            unsafe {
                let _ = SelectObject(s.mem_dc, s.old_bmp);
                let _ = DeleteObject(s.dib.into());
                let _ = DeleteDC(s.mem_dc);
            }
        }
    });
}

fn resolve_source(target: Option<isize>, sel: RectI) -> Option<HWND> {
    unsafe {
        if let Some(h) = target {
            let hw = HWND(h as _);
            if IsWindow(Some(hw)).as_bool() && !IsIconic(hw).as_bool() {
                return Some(hw);
            }
        }
        let cx = (sel.left + sel.right) / 2;
        let cy = (sel.top + sel.bottom) / 2;
        let hit = WindowFromPoint(POINT { x: cx, y: cy });
        if hit.0.is_null() {
            return None;
        }
        let root = GetAncestor(hit, GA_ROOT);
        let hw = if root.0.is_null() { hit } else { root };
        if !IsWindow(Some(hw)).as_bool() || !IsWindowVisible(hw).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hw, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            return None;
        }
        let cls = window_class(hw);
        if matches!(cls.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            return None;
        }
        Some(hw)
    }
}

fn paint_select(hwnd: HWND) {
    SELECT.with(|cell| {
        let mut b = cell.borrow_mut();
        let Some(s) = b.as_mut() else { return };
        let (w, h) = s.size;
        let len = (w * h) as usize;
        let buf = unsafe { std::slice::from_raw_parts_mut(s.pixels, len) };
        buf.fill(bgra(8, 12, 20, 112));
        let mut canvas = Canvas { buf, w, h };

        let sel_local = s.dragging.then(|| RectI { left: s.start.0, top: s.start.1, right: s.curr.0, bottom: s.curr.1 }.normalized());
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let accent_px = bgra(q(s.accent.r), q(s.accent.g), q(s.accent.b), 255);
        let white_px = bgra(255, 255, 255, 200);

        if let Some(r) = sel_local {
            canvas.fill(r, 0);
            canvas.fill(RectI { left: r.left - 2, top: r.top - 2, right: r.right + 2, bottom: r.top }, accent_px);
            canvas.fill(RectI { left: r.left - 2, top: r.bottom, right: r.right + 2, bottom: r.bottom + 2 }, accent_px);
            canvas.fill(RectI { left: r.left - 2, top: r.top, right: r.left, bottom: r.bottom }, accent_px);
            canvas.fill(RectI { left: r.right, top: r.top, right: r.right + 2, bottom: r.bottom }, accent_px);
            if r.w() > 4 && r.h() > 4 {
                canvas.fill(RectI { bottom: r.top + 1, ..r }, white_px);
                canvas.fill(RectI { top: r.bottom - 1, ..r }, white_px);
                canvas.fill(RectI { right: r.left + 1, ..r }, white_px);
                canvas.fill(RectI { left: r.right - 1, ..r }, white_px);
            }
        }

        unsafe {
            let scale = dpi_scale(hwnd);
            let pm_w = GetSystemMetrics(SM_CXSCREEN);
            let hint_text = match s.mode {
                CropMode::Interactive => "Control mode (Tab to switch)  •  Drag to crop  •  Esc to cancel",
                CropMode::Thumbnail => "View mode (Tab to switch)  •  Drag to crop  •  Esc to cancel",
            };
            let hint_w = (430.0 * scale).round() as i32;
            let hint_h = (36.0 * scale).round() as i32;
            let hx = (-s.origin.0 + (pm_w - hint_w) / 2).clamp(16, (w - hint_w - 16).max(16));
            let hy = (-s.origin.1 + (28.0 * scale).round() as i32).clamp(16, (h - hint_h - 16).max(16));
            canvas.pill_label(s.mem_dc, RectI { left: hx, top: hy, right: hx + hint_w, bottom: hy + hint_h }, scale, hint_text, accent_px);

            if let Some(r) = sel_local.filter(|r| r.w() >= 20 && r.h() >= 20) {
                let text = format!("{} × {}", r.w(), r.h());
                let bw = (88.0 * scale).round() as i32;
                let bh = (24.0 * scale).round() as i32;
                let bx = r.left.clamp(8, (w - bw - 8).max(8));
                let by = if r.bottom + bh + 8 < h { r.bottom + 6 } else { (r.top - bh - 6).max(8) };
                canvas.pill_label(s.mem_dc, RectI { left: bx, top: by, right: bx + bw, bottom: by + bh }, scale, &text, accent_px);
            }

            let dst = POINT { x: s.origin.0, y: s.origin.1 };
            let sz = SIZE { cx: w, cy: h };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let _ = UpdateLayeredWindow(hwnd, None, Some(&dst), Some(&sz), Some(s.mem_dc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
        }
    });
}

unsafe extern "system" fn select_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            let (lx, ly) = (lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32);
            SELECT.with(|cell| {
                if let Some(s) = cell.borrow_mut().as_mut() {
                    s.dragging = true;
                    s.start = (lx, ly);
                    s.curr = (lx, ly);
                }
            });
            unsafe {
                let _ = SetCapture(hwnd);
            }
            paint_select(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (lx, ly) = (lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32);
            let redraw = SELECT.with(|cell| {
                if let Some(s) = cell.borrow_mut().as_mut() {
                    if s.dragging {
                        s.curr = (lx, ly);
                        return true;
                    }
                }
                false
            });
            if redraw {
                paint_select(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (lx, ly) = (lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32);
            unsafe {
                let _ = ReleaseCapture();
            }
            SELECT.with(|cell| {
                if let Some(s) = cell.borrow_mut().as_mut() {
                    if s.dragging {
                        s.dragging = false;
                        s.curr = (lx, ly);
                        let local = RectI { left: s.start.0, top: s.start.1, right: s.curr.0, bottom: s.curr.1 }.normalized();
                        if local.w() >= 24 && local.h() >= 24 {
                            s.result = Some((RectI { left: local.left + s.origin.0, top: local.top + s.origin.1, right: local.right + s.origin.0, bottom: local.bottom + s.origin.1 }, s.mode));
                        }
                    }
                }
            });
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 as u16 == VK_TAB.0 => {
            SELECT.with(|cell| {
                if let Some(s) = cell.borrow_mut().as_mut() {
                    s.mode = match s.mode {
                        CropMode::Interactive => CropMode::Thumbnail,
                        CropMode::Thumbnail => CropMode::Interactive,
                    };
                }
            });
            paint_select(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 as u16 == VK_ESCAPE.0 => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

// ---------------------------------------------------------------------------
// Live floating Mini-PiP window (Interactive Reparent + Thumbnail fallback)
// ---------------------------------------------------------------------------

struct Reparented {
    old_parent: HWND,
    old_style: i32,
    old_ex_style: i32,
    old_rect: RectI,
    was_maximized: bool,
    clip_host: HWND,
}

struct PipState {
    source: HWND,
    reparent: Option<Reparented>,
    thumb: isize,
    crop: RectI,
    sel: RectI,
    aspect: f32,
    header_h: i32,
    btn_w: i32,
    mode_w: i32,
    init_size: (i32, i32),
    title: String,
    accent: Color,
    always_on_top: bool,
    opacity_idx: usize,
    opacity: u8,
    hover_btn: Option<u8>,
}

thread_local! {
    static PIP: RefCell<Option<PipState>> = const { RefCell::new(None) };
}

fn header_button(x: i32, y: i32, w: i32, header_h: i32, btn_w: i32, mode_w: i32) -> Option<u8> {
    if y < 0 || y >= header_h {
        return None;
    }
    let from_right = w - x;
    if from_right < 0 {
        return None;
    }
    if from_right < btn_w {
        return Some(3); // Close
    }
    if from_right < btn_w * 2 {
        return Some(2); // Focus source
    }
    if from_right < btn_w * 3 {
        return Some(1); // Opacity
    }
    if from_right < btn_w * 3 + mode_w {
        return Some(0); // Mode toggle
    }
    None
}

fn button_rect(id: u8, w: i32, header_h: i32, btn_w: i32, mode_w: i32) -> RECT {
    let right = match id {
        3 => w,
        2 => w - btn_w,
        1 => w - btn_w * 2,
        _ => w - btn_w * 3,
    };
    let bw = if id == 0 { mode_w } else { btn_w };
    RECT { left: right - bw, top: 0, right, bottom: header_h - 1 }
}

fn attach_reparent(pip_hwnd: HWND, source: HWND, sel: RectI, win_r: RectI, header_h: i32, w: i32, h: i32) -> Option<Reparented> {
    unsafe {
        if window_class(source) == "ApplicationFrameWindow" {
            return None;
        }
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let clip_host = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            0,
            header_h,
            w.max(1),
            (h - header_h).max(1),
            Some(pip_hwnd),
            None,
            Some(hinst.into()),
            None,
        )
        .ok()?;
        let old_parent = GetAncestor(source, GA_PARENT);
        let old_style = GetWindowLongW(source, GWL_STYLE);
        let old_ex_style = GetWindowLongW(source, GWL_EXSTYLE);
        let was_maximized = IsZoomed(source).as_bool();
        // Win32 SetParent returns the previous parent HWND, which is NULL for top-level windows;
        // windows-rs wraps NULL as Err, so always verify via GetAncestor instead of checking SetParent's Result.
        let _ = SetParent(source, Some(clip_host));
        if GetAncestor(source, GA_PARENT) != clip_host {
            let _ = DestroyWindow(clip_host);
            return None;
        }
        let child_style = old_style | WS_CHILD.0 as i32;
        SetWindowLongW(source, GWL_STYLE, child_style);
        let ox = sel.left - win_r.left;
        let oy = sel.top - win_r.top;
        if SetWindowPos(source, None, -ox, -oy, 0, 0, SWP_NOSIZE | SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOACTIVATE).is_err() {
            SetWindowLongW(source, GWL_STYLE, old_style);
            let _ = SetParent(source, None);
            if GetAncestor(source, GA_PARENT) != clip_host {
                let _ = DestroyWindow(clip_host);
            }
            return None;
        }
        Some(Reparented { old_parent, old_style, old_ex_style, old_rect: win_r, was_maximized, clip_host })
    }
}

fn restore_reparented(rep: Reparented, source: HWND) {
    unsafe {
        if IsWindow(Some(source)).as_bool() {
            SetWindowLongW(source, GWL_STYLE, rep.old_style & !(WS_CHILD.0 as i32));
            SetWindowLongW(source, GWL_EXSTYLE, rep.old_ex_style);
            let desktop = GetDesktopWindow();
            let parent = if rep.old_parent.0.is_null() || rep.old_parent == desktop { None } else { Some(rep.old_parent) };
            let _ = SetParent(source, parent);
            let r = rep.old_rect;
            let _ = SetWindowPos(source, None, r.left, r.top, r.w(), r.h(), SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW);
            if rep.was_maximized {
                let _ = ShowWindow(source, SW_MAXIMIZE);
            }
            let _ = SetForegroundWindow(source);
        }
        // Only destroy clip_host once we are sure `source` is no longer its child.
        if IsWindow(Some(rep.clip_host)).as_bool() && (!IsWindow(Some(source)).as_bool() || GetAncestor(source, GA_PARENT) != rep.clip_host) {
            let _ = DestroyWindow(rep.clip_host);
        }
    }
}

fn detach_pip() {
    PIP.with(|cell| {
        if let Some(s) = cell.borrow_mut().as_mut() {
            if let Some(rep) = s.reparent.take() {
                restore_reparented(rep, s.source);
            }
        }
    });
}

fn register_thumb(hwnd: HWND, source: HWND, sel: RectI, win_r: RectI) -> Option<(isize, RectI)> {
    unsafe {
        let thumb = DwmRegisterThumbnail(hwnd, source).ok()?;
        let Ok(src_sz) = DwmQueryThumbnailSourceSize(thumb) else {
            let _ = DwmUnregisterThumbnail(thumb);
            return None;
        };
        let Some(crop) = compute_source_crop(sel, win_r, (src_sz.cx, src_sz.cy)) else {
            let _ = DwmUnregisterThumbnail(thumb);
            return None;
        };
        Some((thumb, crop))
    }
}

fn update_thumb(hwnd: HWND, s: &PipState) {
    if s.thumb == 0 {
        return;
    }
    unsafe {
        let mut rc = RECT::default();
        if GetClientRect(hwnd, &mut rc).is_err() {
            return;
        }
        let dst = RECT { left: 0, top: s.header_h, right: rc.right.max(1), bottom: rc.bottom.max(s.header_h + 1) };
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_VISIBLE | DWM_TNP_RECTSOURCE | DWM_TNP_RECTDESTINATION | DWM_TNP_OPACITY,
            rcSource: s.crop.to_win(),
            rcDestination: dst,
            opacity: 255,
            fVisible: true.into(),
            ..Default::default()
        };
        let _ = DwmUpdateThumbnailProperties(s.thumb, &props);
    }
}

fn toggle_pip_mode(hwnd: HWND) {
    PIP.with(|cell| {
        let mut b = cell.borrow_mut();
        let Some(s) = b.as_mut() else { return };
        if !unsafe { IsWindow(Some(s.source)).as_bool() } {
            return;
        }
        if let Some(rep) = s.reparent.take() {
            let win_r = rep.old_rect;
            restore_reparented(rep, s.source);
            if let Some((thumb, crop)) = register_thumb(hwnd, s.source, s.sel, win_r) {
                s.thumb = thumb;
                s.crop = crop;
                update_thumb(hwnd, s);
            }
        } else {
            let old_thumb = std::mem::take(&mut s.thumb);
            if old_thumb != 0 {
                unsafe {
                    let _ = DwmUnregisterThumbnail(old_thumb);
                }
            }
            let Some(win_r) = win_rect_of(s.source) else { return };
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
            }
            if let Some(rep) = attach_reparent(hwnd, s.source, s.sel, win_r, s.header_h, rc.right, rc.bottom) {
                s.reparent = Some(rep);
            } else if let Some((thumb, crop)) = register_thumb(hwnd, s.source, s.sel, win_r) {
                s.thumb = thumb;
                s.crop = crop;
                update_thumb(hwnd, s);
            }
        }
    });
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn set_pip_opacity(hwnd: HWND, alpha: u8) {
    unsafe {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
    }
    PIP.with(|cell| {
        if let Some(s) = cell.borrow_mut().as_mut() {
            s.opacity = alpha;
            if let Some(i) = OPACITIES.iter().position(|&v| v == alpha) {
                s.opacity_idx = i;
            }
        }
    });
}

fn run_pip(source: HWND, sel: RectI, accent: Color, cfg: Crop) {
    unsafe {
        let Some(win_r) = win_rect_of(source) else { return };
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("AimbarMiniPip");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(pip_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        let ex = WS_EX_TOOLWINDOW | WS_EX_LAYERED | if cfg.always_on_top { WS_EX_TOPMOST } else { WINDOW_EX_STYLE(0) };
        let initial_w = sel.w().max(MIN_PIP_W);
        let initial_h = sel.h().max(48);
        let hwnd = match CreateWindowExW(
            ex,
            class,
            w!("Mini-PiP"),
            WS_POPUP | WS_CLIPCHILDREN,
            sel.left,
            (sel.top - HEADER_BASE).max(0),
            initial_w,
            initial_h + HEADER_BASE,
            None,
            None,
            Some(hinst.into()),
            None,
        ) {
            Ok(h) => h,
            Err(_) => return,
        };

        let scale = dpi_scale(hwnd);
        let header_h = (HEADER_BASE as f32 * scale).round() as i32;
        let btn_w = (BTN_W_BASE as f32 * scale).round() as i32;
        let mode_w = (MODE_W_BASE as f32 * scale).round() as i32;
        let start_alpha = alpha_from_percent(cfg.opacity);

        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as *const _, std::mem::size_of_val(&corner) as u32);
        if cfg.border {
            let border = color_ref(accent);
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as *const _, std::mem::size_of_val(&border) as u32);
        }
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), start_alpha, LWA_ALPHA);

        let aspect = (sel.w() as f32 / sel.h().max(1) as f32).max(0.1);
        let w = sel.w().max(MIN_PIP_W);
        let ch = ((w as f32 / aspect).round() as i32).max(MIN_PIP_H - header_h);
        let h = ch + header_h;

        let mut reparent = None;
        let mut thumb = 0isize;
        let mut crop = RectI { left: 0, top: 0, right: sel.w(), bottom: sel.h() };

        if cfg.mode == CropMode::Interactive {
            reparent = attach_reparent(hwnd, source, sel, win_r, header_h, w, h);
        }
        if reparent.is_none() {
            let Some((t, c)) = register_thumb(hwnd, source, sel, win_r) else {
                let _ = DestroyWindow(hwnd);
                return;
            };
            thumb = t;
            crop = c;
        }

        if let Ok(mut list) = ACTIVE_PIPS.lock() {
            list.push(hwnd.0 as isize);
        }

        let state = PipState {
            source,
            reparent,
            thumb,
            crop,
            sel,
            aspect,
            header_h,
            btn_w,
            mode_w,
            init_size: (w, h),
            title: window_title(source),
            accent,
            always_on_top: cfg.always_on_top,
            opacity_idx: 0,
            opacity: start_alpha,
            hover_btn: None,
        };
        if state.thumb != 0 {
            update_thumb(hwnd, &state);
        }
        PIP.with(|cell| *cell.borrow_mut() = Some(state));

        let insert_after = if cfg.always_on_top { HWND_TOPMOST } else { HWND_NOTOPMOST };
        let _ = SetWindowPos(hwnd, Some(insert_after), sel.left, sel.top - header_h, w, h, SWP_SHOWWINDOW | SWP_NOACTIVATE);
        let _ = SetTimer(Some(hwnd), TIMER_CHECK, 500, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn paint_pip(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let w = rc.right.max(1);
        let h = rc.bottom.max(1);

        let info = PIP.with(|cell| cell.borrow().as_ref().map(|s| (s.header_h, s.btn_w, s.mode_w, s.title.clone(), s.accent, s.hover_btn, s.opacity, s.reparent.is_some())));
        if let Some((header_h, btn_w, mode_w, title, accent, hover_btn, opacity, interactive)) = info {
            let body_br = CreateSolidBrush(COLORREF(0x0010_0C0A));
            FillRect(dc, &RECT { left: 0, top: header_h, right: w, bottom: h }, body_br);
            let _ = DeleteObject(body_br.into());

            let hdr_br = CreateSolidBrush(COLORREF(0x0020_1612));
            FillRect(dc, &RECT { left: 0, top: 0, right: w, bottom: header_h }, hdr_br);
            let _ = DeleteObject(hdr_br.into());
            let div_br = CreateSolidBrush(COLORREF(0x003D_2D26));
            FillRect(dc, &RECT { left: 0, top: header_h - 1, right: w, bottom: header_h }, div_br);
            let _ = DeleteObject(div_br.into());

            let scale = dpi_scale(hwnd);
            let dot = (7.0 * scale).round() as i32;
            let dx = (10.0 * scale).round() as i32;
            let dy = (header_h - dot) / 2;
            let dot_br = CreateSolidBrush(color_ref(accent));
            let old_br = SelectObject(dc, dot_br.into());
            let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
            let _ = Ellipse(dc, dx, dy, dx + dot, dy + dot);
            let _ = SelectObject(dc, old_pen);
            let _ = SelectObject(dc, old_br);
            let _ = DeleteObject(dot_br.into());

            let old_mode = SetBkMode(dc, TRANSPARENT);
            let title_font = make_font(-(12.0 * scale).round() as i32, 600, w!("Segoe UI"));
            let old_font = SelectObject(dc, title_font.into());
            let _ = SetTextColor(dc, COLORREF(0x00F2_EAE4));
            let buttons_w = btn_w * 3 + mode_w;
            let mut tr = RECT { left: dx + dot + (8.0 * scale).round() as i32, top: 0, right: (w - buttons_w - 6).max(dx + dot + 8), bottom: header_h - 1 };
            let mut title_w: Vec<u16> = title.encode_utf16().collect();
            DrawTextW(dc, &mut title_w, &mut tr, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
            let _ = SelectObject(dc, old_font);
            let _ = DeleteObject(title_font.into());

            let icon_font = make_font(-(11.0 * scale).round() as i32, 400, w!("Segoe MDL2 Assets"));
            let small_font = make_font(-(10.0 * scale).round() as i32, 600, w!("Segoe UI"));
            let old_ifont = SelectObject(dc, icon_font.into());
            let pct_text = format!("{}%", ((opacity as f32 / 255.0) * 100.0).round() as u32);

            for id in 0..4u8 {
                let mut br = button_rect(id, w, header_h, btn_w, mode_w);
                let danger = id == 3;
                if hover_btn == Some(id) {
                    let hcol = if danger { COLORREF(0x0032_28C4) } else { COLORREF(0x003E_3028) };
                    let hbr = CreateSolidBrush(hcol);
                    FillRect(dc, &br, hbr);
                    let _ = DeleteObject(hbr.into());
                }
                let text_col = if hover_btn == Some(id) && danger {
                    COLORREF(0x00FF_FFFF)
                } else if id == 0 && interactive {
                    color_ref(accent)
                } else {
                    COLORREF(0x00DE_D2CC)
                };
                let _ = SetTextColor(dc, text_col);
                if id == 0 {
                    let _ = SelectObject(dc, small_font.into());
                    let label = if interactive { "CTRL" } else { "VIEW" };
                    let mut buf: Vec<u16> = label.encode_utf16().collect();
                    DrawTextW(dc, &mut buf, &mut br, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    let _ = SelectObject(dc, icon_font.into());
                } else if id == 1 && opacity < 255 {
                    let _ = SelectObject(dc, small_font.into());
                    let mut buf: Vec<u16> = pct_text.encode_utf16().collect();
                    DrawTextW(dc, &mut buf, &mut br, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    let _ = SelectObject(dc, icon_font.into());
                } else {
                    let glyph = match id {
                        1 => "\u{E706}",
                        2 => "\u{E8A7}",
                        _ => "\u{E8BB}",
                    };
                    let mut buf: Vec<u16> = glyph.encode_utf16().collect();
                    DrawTextW(dc, &mut buf, &mut br, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                }
            }
            let _ = SelectObject(dc, old_ifont);
            let _ = DeleteObject(small_font.into());
            let _ = DeleteObject(icon_font.into());
            SetBkMode(dc, BACKGROUND_MODE(old_mode as u32));
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

fn show_pip_menu(hwnd: HWND, sx: i32, sy: i32) {
    let interactive = PIP.with(|cell| cell.borrow().as_ref().is_some_and(|s| s.reparent.is_some()));
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let mode_label = if interactive { w!("Switch to Thumbnail mode") } else { w!("Switch to Interactive mode") };
        let items = [
            (CMD_MODE, mode_label),
            (CMD_FOCUS, w!("Focus source window")),
            (0, w!("")),
            (CMD_OP_100, w!("Opacity 100%")),
            (CMD_OP_80, w!("Opacity 80%")),
            (CMD_OP_60, w!("Opacity 60%")),
            (CMD_OP_40, w!("Opacity 40%")),
            (0, w!("")),
            (CMD_RESET, w!("Reset size")),
            (CMD_CLOSE, w!("Close Mini-PiP")),
        ];
        for (id, label) in items {
            if id == 0 {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            } else {
                let _ = AppendMenuW(menu, MF_STRING, id, label);
            }
        }
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, sx, sy, None, hwnd, None).0 as usize;
        let _ = DestroyMenu(menu);
        match cmd {
            CMD_MODE => toggle_pip_mode(hwnd),
            CMD_FOCUS => {
                if let Some(src) = PIP.with(|cell| cell.borrow().as_ref().map(|s| s.source)) {
                    focus_window(src);
                }
            }
            CMD_OP_100 => {
                set_pip_opacity(hwnd, 255);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            CMD_OP_80 => {
                set_pip_opacity(hwnd, 204);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            CMD_OP_60 => {
                set_pip_opacity(hwnd, 153);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            CMD_OP_40 => {
                set_pip_opacity(hwnd, 102);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            CMD_RESET => {
                let init = PIP.with(|cell| cell.borrow().as_ref().map(|s| (s.init_size, s.always_on_top)));
                if let (Some(((iw, ih), top)), Some(cur)) = (init, win_rect_of(hwnd)) {
                    let after = if top { HWND_TOPMOST } else { HWND_NOTOPMOST };
                    let _ = SetWindowPos(hwnd, Some(after), cur.left, cur.top, iw, ih, SWP_NOACTIVATE);
                }
            }
            CMD_CLOSE => {
                let _ = DestroyWindow(hwnd);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn pip_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => {
            let sx = lparam.0 as i16 as i32;
            let sy = (lparam.0 >> 16) as i16 as i32;
            let Some(wr) = win_rect_of(hwnd) else { return LRESULT(HTCAPTION as isize) };
            let (x, y) = (sx - wr.left, sy - wr.top);
            let (w, h) = (wr.w(), wr.h());
            let edge = 6;
            let corner = 12;
            let left = x < edge;
            let right = x >= w - edge;
            let top = y < edge;
            let bottom = y >= h - edge;
            let hit = if top && left || (x < corner && y < corner && (left || top)) {
                HTTOPLEFT
            } else if top && right || (x >= w - corner && y < corner && (right || top)) {
                HTTOPRIGHT
            } else if bottom && left || (x < corner && y >= h - corner && (left || bottom)) {
                HTBOTTOMLEFT
            } else if bottom && right || (x >= w - corner && y >= h - corner && (right || bottom)) {
                HTBOTTOMRIGHT
            } else if left {
                HTLEFT
            } else if right {
                HTRIGHT
            } else if top {
                HTTOP
            } else if bottom {
                HTBOTTOM
            } else {
                let on_btn = PIP.with(|cell| cell.borrow().as_ref().and_then(|s| header_button(x, y, w, s.header_h, s.btn_w, s.mode_w)).is_some());
                if on_btn {
                    HTCLIENT
                } else {
                    HTCAPTION
                }
            };
            LRESULT(hit as isize)
        }
        WM_MOUSEMOVE => {
            let (x, y) = (lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32);
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
            }
            let changed = PIP.with(|cell| {
                let mut b = cell.borrow_mut();
                let Some(s) = b.as_mut() else { return false };
                let hover = header_button(x, y, rc.right, s.header_h, s.btn_w, s.mode_w);
                std::mem::replace(&mut s.hover_btn, hover) != hover
            });
            if changed {
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let changed = PIP.with(|cell| cell.borrow_mut().as_mut().is_some_and(|s| s.hover_btn.take().is_some()));
            if changed {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = (lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32);
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
            }
            let action = PIP.with(|cell| cell.borrow().as_ref().and_then(|s| Some((header_button(x, y, rc.right, s.header_h, s.btn_w, s.mode_w)?, s.source, s.opacity_idx))));
            if let Some((btn, source, op_idx)) = action {
                match btn {
                    0 => toggle_pip_mode(hwnd),
                    1 => {
                        let next = (op_idx + 1) % OPACITIES.len();
                        set_pip_opacity(hwnd, OPACITIES[next]);
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    2 => focus_window(source),
                    _ => unsafe {
                        let _ = DestroyWindow(hwnd);
                    },
                }
            }
            LRESULT(0)
        }
        WM_NCLBUTTONDBLCLK | WM_LBUTTONDBLCLK => {
            if let Some(src) = PIP.with(|cell| cell.borrow().as_ref().map(|s| s.source)) {
                focus_window(src);
            }
            LRESULT(0)
        }
        WM_NCRBUTTONUP | WM_RBUTTONUP => {
            let (sx, sy) = if msg == WM_RBUTTONUP {
                let mut p = POINT { x: lparam.0 as i16 as i32, y: (lparam.0 >> 16) as i16 as i32 };
                unsafe {
                    let _ = ClientToScreen(hwnd, &mut p);
                }
                (p.x, p.y)
            } else {
                (lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32)
            };
            show_pip_menu(hwnd, sx, sy);
            LRESULT(0)
        }
        WM_SIZING => {
            let rp = lparam.0 as *mut RECT;
            if !rp.is_null() {
                PIP.with(|cell| {
                    if let Some(s) = cell.borrow().as_ref() {
                        unsafe {
                            let r = RectI::from_win(*rp);
                            let next = if s.reparent.is_some() {
                                let mut out = r;
                                if out.w() < MIN_PIP_W {
                                    out.right = out.left + MIN_PIP_W;
                                }
                                if out.h() < MIN_PIP_H {
                                    out.bottom = out.top + MIN_PIP_H;
                                }
                                out
                            } else {
                                lock_aspect(wparam.0 as u32, r, s.aspect, s.header_h, MIN_PIP_W, MIN_PIP_H)
                            };
                            *rp = next.to_win();
                        }
                    }
                });
            }
            LRESULT(1)
        }
        WM_SIZE => {
            PIP.with(|cell| {
                if let Some(s) = cell.borrow().as_ref() {
                    if let Some(rep) = &s.reparent {
                        unsafe {
                            let mut rc = RECT::default();
                            if GetClientRect(hwnd, &mut rc).is_ok() {
                                let _ = SetWindowPos(rep.clip_host, None, 0, s.header_h, rc.right.max(1), (rc.bottom - s.header_h).max(1), SWP_NOZORDER | SWP_NOACTIVATE);
                            }
                        }
                    } else {
                        update_thumb(hwnd, s);
                    }
                }
            });
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            let ctrl = (wparam.0 as u32) & MK_CONTROL.0 != 0;
            if ctrl {
                let next = PIP.with(|cell| {
                    cell.borrow().as_ref().map(|s| {
                        let step = if delta > 0 { 25 } else { -25 };
                        (s.opacity as i32 + step).clamp(90, 255) as u8
                    })
                });
                if let Some(alpha) = next {
                    set_pip_opacity(hwnd, alpha);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            } else if let Some(cur) = win_rect_of(hwnd) {
                let next = PIP.with(|cell| cell.borrow().as_ref().filter(|s| s.reparent.is_none()).map(|s| (zoom_rect(cur, delta, s.aspect, s.header_h), s.always_on_top)));
                if let Some((r, top)) = next {
                    let after = if top { HWND_TOPMOST } else { HWND_NOTOPMOST };
                    unsafe {
                        let _ = SetWindowPos(hwnd, Some(after), r.left, r.top, r.w(), r.h(), SWP_NOACTIVATE);
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 as u16 == VK_ESCAPE.0 => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_CHECK => {
            let still_attached = PIP.with(|cell| {
                cell.borrow().as_ref().is_some_and(|s| unsafe {
                    if !IsWindow(Some(s.source)).as_bool() {
                        return false;
                    }
                    if let Some(rep) = &s.reparent {
                        return GetAncestor(s.source, GA_PARENT) == rep.clip_host;
                    }
                    true
                })
            });
            if !still_attached {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            detach_pip();
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            paint_pip(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_CHECK);
            }
            detach_pip();
            PIP.with(|cell| {
                if let Some(s) = cell.borrow_mut().take() {
                    if s.thumb != 0 {
                        unsafe {
                            let _ = DwmUnregisterThumbnail(s.thumb);
                        }
                    }
                }
            });
            if let Ok(mut list) = ACTIVE_PIPS.lock() {
                list.retain(|&h| h != hwnd.0 as isize);
            }
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_crop_maps_and_clamps_to_thumbnail_space() {
        let win = RectI { left: 100, top: 50, right: 900, bottom: 650 };
        let sel = RectI { left: 300, top: 150, right: 700, bottom: 450 };
        let c = compute_source_crop(sel, win, (1600, 1200)).unwrap();
        assert_eq!(c, RectI { left: 400, top: 200, right: 1200, bottom: 800 });

        let edge = RectI { left: 0, top: 0, right: 300, bottom: 250 };
        let c2 = compute_source_crop(edge, win, (800, 600)).unwrap();
        assert_eq!(c2, RectI { left: 0, top: 0, right: 200, bottom: 200 });
    }

    #[test]
    fn source_crop_rejects_tiny_or_outside_selection() {
        let win = RectI { left: 100, top: 100, right: 500, bottom: 400 };
        assert_eq!(compute_source_crop(RectI { left: 110, top: 110, right: 120, bottom: 120 }, win, (400, 300)), None);
        assert_eq!(compute_source_crop(RectI { left: 600, top: 600, right: 700, bottom: 700 }, win, (400, 300)), None);
    }

    #[test]
    fn lock_aspect_preserves_ratio_across_edges() {
        let start = RectI { left: 100, top: 100, right: 500, bottom: 328 };
        let r = lock_aspect(WMSZ_RIGHT, RectI { right: 600, ..start }, 2.0, 28, 160, 84);
        assert_eq!((r.left, r.top, r.w(), r.h() - 28), (100, 100, 500, 250));

        let l = lock_aspect(WMSZ_LEFT, RectI { left: 200, ..start }, 2.0, 28, 160, 84);
        assert_eq!((l.right, l.top, l.w(), l.h() - 28), (500, 100, 300, 150));

        let b = lock_aspect(WMSZ_BOTTOM, RectI { bottom: 428, ..start }, 2.0, 28, 160, 84);
        assert_eq!((b.left, b.top, b.w(), b.h() - 28), (100, 100, 600, 300));

        let tl = lock_aspect(WMSZ_TOPLEFT, RectI { left: 0, top: 50, ..start }, 2.0, 28, 160, 84);
        assert_eq!((tl.right, tl.bottom, tl.w(), tl.h() - 28), (500, 328, 500, 250));
    }

    #[test]
    fn zoom_rect_scales_around_center_within_bounds() {
        let start = RectI { left: 200, top: 200, right: 600, bottom: 428 };
        let z = zoom_rect(start, 120, 2.0, 28);
        assert_eq!((z.w(), z.h() - 28), (440, 220));
        assert_eq!(((z.left + z.right) / 2, (z.top + z.bottom) / 2), (400, 314));

        let tiny = zoom_rect(RectI { left: 0, top: 0, right: 160, bottom: 108 }, -120, 2.0, 28);
        assert_eq!(tiny.w(), 160);
        let huge = zoom_rect(RectI { left: 0, top: 0, right: 1400, bottom: 728 }, 120, 2.0, 28);
        assert_eq!(huge.w(), 1400);
    }
}
