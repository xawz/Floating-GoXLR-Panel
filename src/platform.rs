//! Small Win32 layered-window presenter. No browser, hooks, appbars, or
//! foreground activation. Only the pixels in the supplied premultiplied
//! alpha frame participate in hit testing; fully transparent gaps pass through.
use crate::brightness::DisplayInfo;
use std::{ffi::c_void, mem::size_of, ptr};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{COLORREF, GetLastError, HINSTANCE, HWND, POINT, SIZE, ERROR_CLASS_ALREADY_EXISTS},
        Graphics::Gdi::{
            CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
            SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
            HBITMAP, HDC, HGDIOBJ, AC_SRC_ALPHA, AC_SRC_OVER,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::{TrackMouseEvent, TRACKMOUSEEVENT, TME_LEAVE},
            WindowsAndMessaging::{
                CreateWindowExW, GetClassInfoW, GetWindowLongPtrW, IsWindowVisible,
                LoadCursorW, LoadIconW, RegisterClassW, SetWindowPos, UpdateLayeredWindow,
                GWL_EXSTYLE, HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, IDI_APPLICATION, SWP_NOACTIVATE,
                SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
                ULW_ALPHA, WNDCLASSW, WNDPROC, WS_EX_LAYERED, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
            },
        },
    },
};

const CLASS: PCWSTR = w!("FloatingGoXLRPanelNative");
const MAX_DIMENSION: u32 = 8192;
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

fn win_error(context: &str) -> String {
    format!("{context}: {}", windows::core::Error::from_thread())
}
fn valid_slot(slot: u32) -> bool { (1..=64).contains(&slot) }

/// Register the owner-supplied native window procedure once per process.
pub fn register_class(wndproc: WNDPROC) -> Result<(HINSTANCE, PCWSTR), String> {
    let Some(proc) = wndproc else { return Err("Missing panel window procedure.".into()); };
    unsafe {
        let module = GetModuleHandleW(PCWSTR::null())
            .map_err(|e| format!("Resolve application instance: {e}"))?;
        let instance = HINSTANCE(module.0);
        let cursor = LoadCursorW(None, IDC_ARROW).map_err(|e| format!("Load cursor: {e}"))?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            hCursor: cursor,
            // MAKEINTRESOURCEW(1): app-owned shared icon, with stock fallback.
            hIcon: LoadIconW(Some(instance), PCWSTR(1usize as *const u16))
                .or_else(|_| LoadIconW(None, IDI_APPLICATION)).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            if GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(win_error("Register floating panel window"));
            }
            // The class may already be owned by this exact procedure (e.g.
            // an isolated test). Never use an unrelated same-name class.
            let mut existing = WNDCLASSW::default();
            GetClassInfoW(Some(instance), CLASS, &mut existing)
                .map_err(|e| format!("Verify panel window class: {e}"))?;
            if !existing.lpfnWndProc.is_some_and(|p| std::ptr::fn_addr_eq(p, proc)) {
                return Err("Unexpected existing panel window class.".into());
            }
        }
        Ok((instance, CLASS))
    }
}

/// A hidden, taskbar/Alt-Tab excluded popup. Slot is WM_NCCREATE lpCreateParams.
/// Real windows allow deliberate focus; presentation itself never activates.
pub fn create_window(instance: HINSTANCE, class: PCWSTR, slot: u32, offscreen: bool) -> Result<HWND, String> {
    if !valid_slot(slot) || class.is_null() { return Err("Invalid panel window identity.".into()); }
    let mut style = WS_EX_LAYERED | WS_EX_TOOLWINDOW;
    if offscreen { style |= WS_EX_NOACTIVATE; }
    let (x, y) = if offscreen { offscreen_position(slot) } else { (0, 0) };
    unsafe {
        CreateWindowExW(
            style, class, w!("Floating GoXLR Panel"), WS_POPUP, x, y, 1, 1,
            None, None, Some(instance), Some(slot as usize as *const c_void),
        ).map_err(|e| format!("Create floating panel window: {e}"))
    }
}

fn checked_frame(width: u32, height: u32, pixels: &[u8]) -> Result<usize, String> {
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err("Invalid panel frame dimensions.".into());
    }
    let count = (width as usize).checked_mul(height as usize)
        .and_then(|v| v.checked_mul(4)).ok_or("Panel frame size overflow.")?;
    if count > MAX_FRAME_BYTES || pixels.len() != count {
        return Err("Panel frame byte count does not match dimensions.".into());
    }
    // Prevent non-premultiplied RGB (especially invisible pixels with stray
    // color) from creating incorrect compositing or accidental visible fringes.
    if pixels.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]) {
        return Err("Panel frame must contain premultiplied BGRA pixels.".into());
    }
    Ok(count)
}

struct ScreenDc(HDC);
impl Drop for ScreenDc {
    fn drop(&mut self) { unsafe { let _ = ReleaseDC(None, self.0); } }
}
struct MemoryDc(HDC);
impl Drop for MemoryDc {
    fn drop(&mut self) { unsafe { let _ = DeleteDC(self.0); } }
}
struct Dib(HBITMAP);
impl Drop for Dib {
    fn drop(&mut self) { unsafe { let _ = DeleteObject(HGDIOBJ(self.0.0)); } }
}
struct Selected { dc: HDC, previous: HGDIOBJ }
impl Drop for Selected {
    fn drop(&mut self) { unsafe { let _ = SelectObject(self.dc, self.previous); } }
}

/// Present the renderer's physical-pixel premultiplied BGRA image. GDI resources
/// are scoped to one update and restored/destroyed on every error path.
pub fn present(
    hwnd: HWND, x: i32, y: i32, width: u32, height: u32,
    premul_bgra: &[u8], topmost: bool,
) -> Result<(), String> {
    let bytes = checked_frame(width, height, premul_bgra)?;
    if hwnd.is_invalid() ||
        x.checked_add(width as i32).is_none() || y.checked_add(height as i32).is_none() {
        return Err("Invalid floating panel window or position.".into());
    }
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() { return Err(win_error("Get screen display context")); }
        let screen = ScreenDc(screen);
        let memory = CreateCompatibleDC(Some(screen.0));
        if memory.is_invalid() { return Err(win_error("Create panel memory context")); }
        let memory = MemoryDc(memory);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // top-down BGRA, no row reversal
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: bytes as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels: *mut c_void = ptr::null_mut();
        let bitmap = CreateDIBSection(Some(screen.0), &bmi, DIB_RGB_COLORS, &mut pixels, None, 0)
            .map_err(|e| format!("Allocate panel frame: {e}"))?;
        let bitmap = Dib(bitmap);
        if pixels.is_null() { return Err("Panel frame allocation returned no memory.".into()); }
        ptr::copy_nonoverlapping(premul_bgra.as_ptr(), pixels.cast::<u8>(), bytes);
        let previous = SelectObject(memory.0, HGDIOBJ(bitmap.0.0));
        if previous.is_invalid() { return Err(win_error("Select panel frame")); }
        // Declared after bitmap and memory so it restores the original GDI
        // selection before either owner is destroyed, including on failure.
        let _selection = Selected { dc: memory.0, previous };
        let dst = POINT { x, y };
        let src = POINT { x: 0, y: 0 };
        let size = SIZE { cx: width as i32, cy: height as i32 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        UpdateLayeredWindow(
            hwnd, Some(screen.0), Some(&dst), Some(&size), Some(memory.0),
            Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA,
        ).map_err(|e| format!("Present layered panel: {e}"))?;

        // UpdateLayeredWindow does not raise the window. Change z-order only
        // on an actual Always-on-top switch; show only after a frame exists.
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let was_topmost = (style & WS_EX_TOPMOST.0) != 0;
        let visible = IsWindowVisible(hwnd).as_bool();
        if was_topmost != topmost || !visible {
            let mut flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            let insert = if was_topmost != topmost {
                Some(if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST })
            } else {
                flags |= SWP_NOZORDER;
                None
            };
            if !visible { flags |= SWP_SHOWWINDOW; }
            SetWindowPos(hwnd, insert, 0, 0, 0, 0, flags)
                .map_err(|e| format!("Show floating panel without activation: {e}"))?;
        }
    }
    Ok(())
}

fn offscreen_position(slot: u32) -> (i32, i32) {
    // Synthetic fixture windows remain far outside ordinary desktops and
    // cannot become foreground. Avoid coordinates below Win32's common
    // signed-16-bit message range.
    let i=slot.clamp(1,64) as i32-1;
    (-30_000+(i%8)*1_000,-30_000+(i/8)*1_200)
}

/// Physical monitor bounds; normalized offset is along the selected edge.
/// The combined frame is clamped inside the monitor wherever it can fit.
pub fn window_position(
    display: &DisplayInfo, edge: &str, offset: f64, width: u32, height: u32,
    offscreen: bool, slot: u32,
) -> (i32, i32) {
    if offscreen { return offscreen_position(slot); }
    let left = i64::from(display.x);
    let top = i64::from(display.y);
    let dw = i64::from(display.width.max(1));
    let dh = i64::from(display.height.max(1));
    let fw = i64::from(width);
    let fh = i64::from(height);
    let rightmost = left + (dw - fw).max(0);
    let bottommost = top + (dh - fh).max(0);
    let f = if offset.is_finite() { offset.clamp(0., 1.) } else { 0.5 };
    let center_x = (left + (dw as f64 * f - fw as f64 / 2.).round() as i64).clamp(left, rightmost);
    let center_y = (top + (dh as f64 * f - fh as f64 / 2.).round() as i64).clamp(top, bottommost);
    let (x, y) = match edge {
        "left" => (left, center_y),
        "top" => (center_x, top),
        "bottom" => (center_x, bottommost),
        _ => (rightmost, center_y),
    };
    let i32s = |v:i64| v.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    (i32s(x), i32s(y))
}

/// Native leave notification only; no cursor polling or global hook.
pub fn track_mouse_leave(hwnd: HWND) -> Result<(), String> {
    if hwnd.is_invalid() { return Err("Invalid panel window for mouse tracking.".into()); }
    let mut event = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0,
    };
    unsafe { TrackMouseEvent(&mut event) }.map_err(|e| format!("Track panel pointer: {e}"))
}

/// Native geometry observation for unfolded and collapsed panels, including
/// fully transparent regions. Never changes activation, pointer, z-order or
/// hit testing. The edge tab always takes precedence over the panel body.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum HoverRegion { Body, Tab, Outside }

fn client_point_at(hwnd:HWND,screen_x:i32,screen_y:i32)->Option<(POINT,RECT)> {
    use windows::Win32::{
        Graphics::Gdi::ScreenToClient,
        UI::WindowsAndMessaging::GetClientRect,
    };
    if hwnd.is_invalid() || !unsafe{IsWindow(Some(hwnd))}.as_bool() ||
        !unsafe{IsWindowVisible(hwnd)}.as_bool() {return None;}
    let mut p=POINT{x:screen_x,y:screen_y};
    let mut client=RECT::default();
    unsafe {
        if !ScreenToClient(hwnd,&mut p).as_bool() || GetClientRect(hwnd,&mut client).is_err() {
            return None;
        }
    }
    if p.x<client.left || p.x>=client.right || p.y<client.top || p.y>=client.bottom {
        return None;
    }
    Some((p,client))
}

fn contains_bounded(r:&crate::render::Rect,p:POINT,client:RECT)->bool {
    let (l,t,r,b)=(i64::from(r.x),i64::from(r.y),i64::from(r.x)+i64::from(r.w),i64::from(r.y)+i64::from(r.h));
    // Reject stale/out-of-window rectangles and malformed dimensions. Use
    // i64 addition rather than overflowing untrusted/stale i32 geometry.
    if l<i64::from(client.left)||t<i64::from(client.top)||r>i64::from(client.right)
        ||b>i64::from(client.bottom)||r<=l||b<=t {return false;}
    i64::from(p.x)>=l&&i64::from(p.x)<r&&i64::from(p.y)>=t&&i64::from(p.y)<b
}

fn region_at_client(p:POINT,client:RECT,body:&crate::render::Rect,tab:&crate::render::Rect)->HoverRegion {
    if contains_bounded(tab,p,client){HoverRegion::Tab}
    else if contains_bounded(body,p,client){HoverRegion::Body}
    else{HoverRegion::Outside}
}

pub fn hover_region_at(
    hwnd:HWND,body:&crate::render::Rect,tab:&crate::render::Rect,screen_x:i32,screen_y:i32
)->HoverRegion {
    client_point_at(hwnd,screen_x,screen_y).map_or(HoverRegion::Outside,
        |(p,client)|region_at_client(p,client,body,tab))
}

fn cursor_position()->Option<POINT> {
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut p=POINT::default();unsafe{GetCursorPos(&mut p)}.ok()?;Some(p)
}

pub fn hover_region_cursor(hwnd:HWND,body:&crate::render::Rect,tab:&crate::render::Rect)->HoverRegion {
    cursor_position().map_or(HoverRegion::Outside,|p|hover_region_at(hwnd,body,tab,p.x,p.y))
}

/// Geometric wake candidate for the fully transparent mixer body. Win32
/// continues passing these pixels through; only the application's own
/// renderer may reveal them. No synthetic input or focus manipulation.
pub fn zero_hover_at(
    hwnd: HWND, panel_rect: &crate::render::Rect, tab_rect: &crate::render::Rect,
    screen_x:i32, screen_y:i32,
) -> Option<(i32,i32)> {
    let (p,client)=client_point_at(hwnd,screen_x,screen_y)?;
    if region_at_client(p,client,panel_rect,tab_rect)==HoverRegion::Body {Some((p.x,p.y))} else{None}
}

pub fn zero_hover_cursor(
    hwnd: HWND, panel_rect: &crate::render::Rect, tab_rect: &crate::render::Rect,
) -> Option<(i32,i32)> {
    let p=cursor_position()?;zero_hover_at(hwnd,panel_rect,tab_rect,p.x,p.y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{
        Foundation::{LPARAM, LRESULT, RECT, WPARAM},
        System::Threading::{GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS},
        UI::WindowsAndMessaging::{DefWindowProcW, DestroyWindow, GetForegroundWindow, GetWindowRect},
    };

    fn display() -> DisplayInfo {
        DisplayInfo { id:"mock-left".into(), name:"Mock".into(), x:-1920, y:0,
            width:1920, height:1080, primary:false, dpi:96 }
    }
    #[test]
    fn physical_positions_follow_all_edges_and_negative_origins() {
        let d=display();
        assert_eq!(window_position(&d,"left",0.5,220,188,false,2),(-1920,446));
        assert_eq!(window_position(&d,"right",0.5,220,188,false,2),(-220,446));
        assert_eq!(window_position(&d,"top",0.5,220,188,false,2),(-1070,0));
        assert_eq!(window_position(&d,"bottom",0.5,220,188,false,2),(-1070,892));
        assert_eq!(window_position(&d,"top",-2.,220,188,false,2),(-1920,0));
        assert_eq!(window_position(&d,"bottom",2.,220,188,false,2),(-220,892));
        assert_eq!(window_position(&d,"right",f64::NAN,220,188,false,2),(-220,446));
        assert_eq!(window_position(&d,"right",1.,5000,4000,false,2),(-1920,0));
        let (x,y)=window_position(&d,"right",0.5,220,188,true,2);
        assert!(x < -20_000 && y < -20_000);
    }
    #[test]
    fn only_bounded_exact_premultiplied_frames_pass() {
        assert!(checked_frame(1,1,&[15,20,35,35]).is_ok());
        assert!(checked_frame(1,1,&[0,0,0,0]).is_ok());
        assert!(checked_frame(1,1,&[1,0,0,0]).is_err());
        assert!(checked_frame(1,1,&[0,0,0]).is_err());
        assert!(checked_frame(0,1,&[]).is_err());
        assert!(checked_frame(u32::MAX,u32::MAX,&[]).is_err());
        assert!(checked_frame(MAX_DIMENSION,MAX_DIMENSION,&[]).is_err());
    }
    unsafe extern "system" fn test_proc(hwnd: HWND,msg:u32,w:WPARAM,l:LPARAM)->LRESULT {
        DefWindowProcW(hwnd,msg,w,l)
    }
    struct TestWindow(HWND);
    impl Drop for TestWindow {
        fn drop(&mut self){unsafe{let _=DestroyWindow(self.0);}}
    }
    #[test]
    fn zero_opacity_hover_maps_offscreen_client_body_and_excludes_tab() {
        let (instance,class)=register_class(Some(test_proc)).unwrap();
        let window=TestWindow(create_window(instance,class,3,true).unwrap());
        let (x,y)=offscreen_position(3);
        let panel=crate::render::Rect{x:8,y:8,w:48,h:40};
        let tab=crate::render::Rect{x:0,y:20,w:8,h:16};
        let screen=RECT{left:x,top:y,right:x+80,bottom:y+64};
        // Never display this synthetic window on any physical monitor.
        assert!(unsafe{MonitorFromRect(&screen,MONITOR_DEFAULTTONULL)}.is_invalid());
        assert!(zero_hover_at(window.0,&panel,&tab,x+20,y+20).is_none());
        let mut frame=vec![0u8;80*64*4];
        for ty in tab.y..tab.y+tab.h {for tx in tab.x..tab.x+tab.w {
            let i=(ty as usize*80+tx as usize)*4;
            frame[i..i+4].copy_from_slice(&[255,255,255,255]);
        }}
        present(window.0,x,y,80,64,&frame,false).unwrap();
        assert_eq!(hover_region_at(window.0,&panel,&tab,x+20,y+20),HoverRegion::Body);
        assert_eq!(hover_region_at(window.0,&panel,&tab,x+4,y+24),HoverRegion::Tab);
        assert_eq!(hover_region_at(window.0,&panel,&tab,x+4,y+4),HoverRegion::Outside);
        let empty=crate::render::Rect::default();
        assert_eq!(hover_region_at(window.0,&empty,&tab,x+20,y+20),HoverRegion::Outside);
        assert_eq!(hover_region_at(window.0,&empty,&tab,x+4,y+24),HoverRegion::Tab);
        let overlapping=crate::render::Rect{x:16,y:16,w:12,h:12};
        assert_eq!(hover_region_at(window.0,&panel,&overlapping,x+20,y+20),HoverRegion::Tab);
        use windows::Win32::UI::WindowsAndMessaging::{GetClassLongPtrW,GCLP_HICON};
        assert_ne!(unsafe{GetClassLongPtrW(window.0,GCLP_HICON)},0);
        assert_eq!(zero_hover_at(window.0,&panel,&tab,x+20,y+20),Some((20,20)));
        assert_eq!(zero_hover_at(window.0,&panel,&tab,x+8,y+8),Some((8,8)));
        assert_eq!(zero_hover_at(window.0,&panel,&tab,x+55,y+47),Some((55,47)));
        for (sx,sy) in [(x-1,y+20),(x+4,y+24),(x+6,y+52),(x+56,y+20),
            (x+20,y+48),(x+80,y+20),(x+20,y+64),(x+20,y-1)] {
            assert_eq!(zero_hover_at(window.0,&panel,&tab,sx,sy),None);
        }
        // Exclude a visible tab even if a stale/current tab rectangle
        // overlaps the logical body; no synthetic click or mouse move.
        let overlapping_tab=crate::render::Rect{x:16,y:16,w:12,h:12};
        assert!(zero_hover_at(window.0,&panel,&overlapping_tab,x+20,y+20).is_none());
        let bad=crate::render::Rect{x:8,y:8,w:i32::MAX,h:40};
        assert!(zero_hover_at(window.0,&bad,&tab,x+20,y+20).is_none());
        assert!(zero_hover_at(HWND::default(),&panel,&tab,x+20,y+20).is_none());
        assert_ne!(unsafe{GetForegroundWindow()},window.0);
    }


    #[test]
    fn actual_offscreen_layered_frame_is_nonactivating_and_gdi_bounded() {
        let (instance,class)=register_class(Some(test_proc)).unwrap();
        let window=TestWindow(create_window(instance,class,1,true).unwrap());
        assert!(!unsafe{IsWindowVisible(window.0)}.as_bool());
        let mut frame=vec![0u8;32*24*4];
        for p in frame.chunks_exact_mut(4).skip(32).take(32) {p.copy_from_slice(&[50,60,80,100]);}
        let (x,y)=offscreen_position(1);
        present(window.0,x,y,32,24,&frame,false).unwrap();
        assert!(unsafe{IsWindowVisible(window.0)}.as_bool());
        let mut r=RECT::default();
        unsafe{GetWindowRect(window.0,&mut r)}.unwrap();
        assert_eq!((r.left,r.top,r.right-r.left,r.bottom-r.top),(x,y,32,24));
        assert_ne!(unsafe{GetForegroundWindow()},window.0);
        let process=unsafe{GetCurrentProcess()};
        let before=unsafe{GetGuiResources(process,GR_GDIOBJECTS)};
        for i in 0..24 {
            present(window.0,x,y,32,24,&frame,i%2==0).unwrap();
        }
        let after=unsafe{GetGuiResources(process,GR_GDIOBJECTS)};
        if before > 0 && after > 0 { assert!(after <= before+1,"GDI handle leak: {before} -> {after}"); }
        let style=unsafe{GetWindowLongPtrW(window.0,GWL_EXSTYLE)} as u32;
        assert_eq!(style & WS_EX_TOPMOST.0,0);
        assert_ne!(unsafe{GetForegroundWindow()},window.0);
    }
}
// App-owned layered tracking tooltip. Do not use common-controls tooltip
// messages: the legacy v5 comctl32 display path can access-violate on hover.
// All strings remain Rust-owned; the OS receives only copied image pixels.
use std::cell::RefCell;
use windows::Win32::{
    Foundation::{LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{ClientToScreen, GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONULL},
    UI::WindowsAndMessaging::{
        DefWindowProcW, DestroyWindow, IsWindow, HTTRANSPARENT, MA_NOACTIVATE,
        WM_MOUSEACTIVATE, WM_NCHITTEST, WS_EX_TRANSPARENT,
    },
};

const TIP_CLASS: PCWSTR = w!("FloatingGoXLRTooltipNative");

#[derive(PartialEq)]
struct TipPresentation {
    words: String,
    anchor: RECT,
    dpi: u32,
    dark: bool,
    topmost: bool,
    offscreen: bool,
}
struct Tip { window: HWND, owner: HWND, current: Option<TipPresentation> }
thread_local! {
    static HOVER_TIP: RefCell<Option<Tip>> = const { RefCell::new(None) };
}

fn safe_tooltip_label(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(256)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn tooltip_position(anchor: RECT, work: RECT, width: i32, height: i32) -> (i32, i32) {
    let (left, right, top, bottom) = (work.left.saturating_add(4),
        work.right.saturating_sub(4), work.top.saturating_add(4), work.bottom.saturating_sub(4));
    let w = width.max(1);
    let h = height.max(1);
    let max_x = right.saturating_sub(w).max(left);
    let max_y = bottom.saturating_sub(h).max(top);
    let center = i64::from(anchor.left) + (i64::from(anchor.right) - i64::from(anchor.left) - i64::from(w)) / 2;
    let x = center.clamp(i64::from(left), i64::from(max_x)) as i32;
    let below = anchor.bottom.saturating_add(7);
    let above = anchor.top.saturating_sub(h).saturating_sub(7);
    let y = if below <= max_y { below } else { above }.clamp(top, max_y);
    (x, y)
}

/// Tooltip is a real click-through layered window, independent from the panel.
/// It never accepts focus, keyboard, or pointer input and has no object pointer
/// or transient string buffer attached to the native window.
unsafe extern "system" fn tooltip_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

fn register_tooltip_class() -> Result<HINSTANCE, String> {
    unsafe {
        let module = GetModuleHandleW(PCWSTR::null())
            .map_err(|e| format!("Resolve hover label instance: {e}"))?;
        let instance = HINSTANCE(module.0);
        let class = WNDCLASSW {
            lpfnWndProc: Some(tooltip_proc),
            hInstance: instance,
            lpszClassName: TIP_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            if GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(win_error("Register layered hover label"));
            }
            let mut existing = WNDCLASSW::default();
            GetClassInfoW(Some(instance), TIP_CLASS, &mut existing)
                .map_err(|e| format!("Verify hover label window class: {e}"))?;
            if !existing.lpfnWndProc.is_some_and(|p| std::ptr::fn_addr_eq(p, tooltip_proc as unsafe extern "system" fn(HWND,u32,WPARAM,LPARAM)->LRESULT)) {
                return Err("Unexpected existing hover label window class.".into());
            }
        }
        Ok(instance)
    }
}

/// The synthetic (offscreen) host is never clamped onto a real monitor. Both
/// its anchor and tip rectangle must have zero intersection with displays.
/// Normal production anchors must belong to a real monitor.
fn tip_location(anchor: RECT, width: u32, height: u32, offscreen: bool) -> Result<(i32,i32),String> {
    let w = i32::try_from(width).map_err(|_| "Invalid hover label width")?;
    let h = i32::try_from(height).map_err(|_| "Invalid hover label height")?;
    if w <= 0 || h <= 0 { return Err("Invalid hover label size.".into()); }
    let point = POINT {
        x: (i64::from(anchor.left) + (i64::from(anchor.right)-i64::from(anchor.left))/2) as i32,
        y: (i64::from(anchor.top) + (i64::from(anchor.bottom)-i64::from(anchor.top))/2) as i32,
    };
    if offscreen {
        let x = i32::try_from(i64::from(point.x)-i64::from(w)/2).map_err(|_|"Invalid offscreen hover label x")?;
        let y = anchor.bottom.checked_add(7).ok_or("Invalid offscreen hover label y")?;
        let target = RECT { left:x, top:y,
            right:x.checked_add(w).ok_or("Invalid offscreen hover label bounds")?,
            bottom:y.checked_add(h).ok_or("Invalid offscreen hover label bounds")? };
        unsafe {
            if !MonitorFromRect(&anchor, MONITOR_DEFAULTTONULL).is_invalid()
                || !MonitorFromRect(&target, MONITOR_DEFAULTTONULL).is_invalid() {
                return Err("Refusing to show synthetic hover label on an actual monitor.".into());
            }
        }
        return Ok((x,y));
    }
    unsafe {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONULL);
        if monitor.is_invalid() { return Err("No monitor for hover label.".into()); }
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut mi).as_bool() {
            return Err(win_error("Resolve hover label work area"));
        }
        Ok(tooltip_position(anchor, mi.rcWork, w, h))
    }
}

impl Tip {
    fn new(owner: HWND) -> Result<Self,String> {
        if !unsafe { IsWindow(Some(owner)) }.as_bool() {
            return Err("Tooltip owner no longer exists.".into());
        }
        let instance = register_tooltip_class()?;
        let window = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                TIP_CLASS, w!(""), WS_POPUP, 0, 0, 1, 1,
                Some(owner), None, Some(instance), None,
            )
        }.map_err(|e| format!("Create layered hover label: {e}"))?;
        Ok(Self { window, owner, current:None })
    }

    fn update(&mut self, presentation: TipPresentation) -> Result<(),String> {
        if self.current.as_ref() == Some(&presentation)
            && unsafe { IsWindowVisible(self.window) }.as_bool() {
            return Ok(());
        }
        let (width,height,pixels) = crate::render::render_tooltip(&presentation.words,presentation.dpi,presentation.dark)?;
        let (x,y) = tip_location(presentation.anchor,width,height,presentation.offscreen)?;
        present(self.window,x,y,width,height,&pixels,presentation.topmost)?;
        self.current = Some(presentation);
        Ok(())
    }
}

impl Drop for Tip {
    fn drop(&mut self) {
        if unsafe { IsWindow(Some(self.window)) }.as_bool() {
            unsafe { let _ = DestroyWindow(self.window); }
        }
    }
}

/// Display a concise label at a physical hit rectangle without changing
/// panel geometry or foreground activation. Caller handles hover delay
/// and hide; testing is explicitly opt-in and must remain offscreen.
/// Position, palette, DPI, owner, and topmost state are part of the cache.
pub fn tooltip(
    owner: HWND, text: &str, anchor_rect: &crate::render::Rect, dpi:u32, dark:bool, offscreen:bool
) -> Result<(),String> {
    let words = safe_tooltip_label(text);
    if words.is_empty() || anchor_rect.w <= 0 || anchor_rect.h <= 0 {
        hide_tooltip();
        return Ok(());
    }
    if owner.is_invalid() || !unsafe { IsWindow(Some(owner)) }.as_bool() ||
        !unsafe { IsWindowVisible(owner) }.as_bool() {
        hide_tooltip();
        return Err("Invalid or hidden hover label owner.".into());
    }
    let Some(right) = anchor_rect.x.checked_add(anchor_rect.w) else {
        hide_tooltip(); return Err("Invalid hover label anchor.".into());
    };
    let Some(bottom) = anchor_rect.y.checked_add(anchor_rect.h) else {
        hide_tooltip(); return Err("Invalid hover label anchor.".into());
    };
    let mut a = POINT { x: anchor_rect.x, y: anchor_rect.y };
    let mut b = POINT {x:right,y:bottom};
    if !unsafe{ClientToScreen(owner,&mut a)}.as_bool() || !unsafe{ClientToScreen(owner,&mut b)}.as_bool() {
        hide_tooltip();
        return Err("Hover label owner coordinate conversion failed.".into());
    }
    let presentation = TipPresentation {
        anchor:RECT { left:a.x,top:a.y,right:b.x,bottom:b.y }, words,
        dpi:dpi.clamp(48,384), dark, offscreen,
        topmost:unsafe {GetWindowLongPtrW(owner,GWL_EXSTYLE)} as u32 & WS_EX_TOPMOST.0 != 0,
    };
    HOVER_TIP.try_with(|t| {
        let mut state = t.try_borrow_mut().map_err(|_|"Hover label operation already in progress.")?;
        if state.as_ref().is_some_and(|p| p.owner != owner || !unsafe {IsWindow(Some(p.window))}.as_bool()) {
            state.take();
        }
        if state.is_none() { *state = Some(Tip::new(owner)?); }
        // The custom procedure never accesses this state. Failed presentation
        // disposes even a partially displayed window, leaving no stale label.
        match state.as_mut().ok_or("Missing hover label window.")?.update(presentation) {
            Ok(()) => Ok(()),
            Err(e) => { state.take(); Err(e) }
        }
    }).map_err(|_|"Hover label state unavailable.".to_string())?
}

pub fn hide_tooltip() {
    let _=HOVER_TIP.try_with(|t| {
        if let Ok(mut state)=t.try_borrow_mut() { state.take(); }
    });
}

#[cfg(test)]
mod tooltip_tests {
    use super::*;
    use windows::Win32::{
        System::Threading::{GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS},
        UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect, GetWindow, SendMessageW, GW_OWNER},
    };

    #[test]
    fn tooltip_clamps_to_negative_monitor_workarea() {
        let work=RECT{left:-1920,top:0,right:0,bottom:1040};
        let anchor=RECT{left:-60,top:980,right:-12,bottom:1028};
        let (x,y)=tooltip_position(anchor,work,220,36);
        assert!(x>=-1916 && x+220<=-4);
        assert!(y<anchor.top && y>=4);
        let anchor=RECT{left:-1918,top:0,right:-1870,bottom:48};
        let (x,y)=tooltip_position(anchor,work,180,36);
        assert!(x>=-1916 && y>=55 && y+36<=1036);
    }

    #[test]
    fn tooltip_labels_bound_and_strip_control_characters() {
        assert_eq!(safe_tooltip_label(" \tMonitor 2\nBrightness \0"),"Monitor 2 Brightness");
        assert_eq!(safe_tooltip_label(&"x".repeat(1000)).chars().count(),256);
    }

    unsafe extern "system" fn hidden_proc(hwnd: HWND,msg:u32,w:WPARAM,l:LPARAM)->LRESULT {
        DefWindowProcW(hwnd,msg,w,l)
    }
    struct Fixture(HWND);
    impl Drop for Fixture {
        fn drop(&mut self) { hide_tooltip(); unsafe{let _=DestroyWindow(self.0);} }
    }
    fn tip_window() -> HWND {
        HOVER_TIP.with(|t| t.borrow().as_ref().expect("Tip exists").window)
    }
    fn check_tip(window:HWND, owner: HWND, topmost:bool) -> RECT {
        assert!(unsafe{IsWindowVisible(window)}.as_bool());
        assert_ne!(unsafe{GetForegroundWindow()},window);
        assert_eq!(unsafe{GetWindow(window,GW_OWNER)}.unwrap(),owner);
        let style=unsafe{GetWindowLongPtrW(window,GWL_EXSTYLE)} as u32;
        for flag in [WS_EX_LAYERED,WS_EX_TOOLWINDOW,WS_EX_NOACTIVATE,WS_EX_TRANSPARENT] {
            assert_ne!(style & flag.0,0);
        }
        assert_eq!(style & WS_EX_TOPMOST.0 != 0,topmost);
        assert_eq!(unsafe{SendMessageW(window,WM_NCHITTEST,None,None)}.0,HTTRANSPARENT as isize);
        assert_eq!(unsafe{SendMessageW(window,WM_MOUSEACTIVATE,None,None)}.0,MA_NOACTIVATE as isize);
        let mut rect=RECT::default();
        unsafe{GetWindowRect(window,&mut rect)}.unwrap();
        assert!(rect.right>rect.left && rect.bottom>rect.top);
        assert!(rect.left < -20_000 && rect.top < -20_000);
        assert!(unsafe{MonitorFromRect(&rect,MONITOR_DEFAULTTONULL)}.is_invalid());
        rect
    }
    #[test]
    fn layered_tooltip_real_show_update_switch_hide_nonactivation_and_gdi() {
        // Distinct stock owner class. Explicitly offscreen, no monitor clamp
        // or physical pointer/input. Actual native show/update/destroy paths,
        // including rapid text replacements (the old test only registered).
        let module=unsafe{GetModuleHandleW(PCWSTR::null())}.unwrap();
        let class=w!("FloatingGoXLRTooltipFixture");
        let wc=WNDCLASSW{lpfnWndProc:Some(hidden_proc),hInstance:HINSTANCE(module.0),lpszClassName:class,..Default::default()};
        assert_ne!(unsafe{RegisterClassW(&wc)},0);
        let owner=Fixture(create_window(HINSTANCE(module.0),class,1,true).unwrap());
        let owner2=Fixture(create_window(HINSTANCE(module.0),class,2,true).unwrap());
        let f=vec![255u8;64*64*4];
        for (slot,o) in [(1,&owner),(2,&owner2)] {
            let (x,y)=offscreen_position(slot);
            let rect=RECT{left:x,top:y,right:x+64,bottom:y+64};
            assert!(unsafe{MonitorFromRect(&rect,MONITOR_DEFAULTTONULL)}.is_invalid());
            present(o.0,x,y,64,64,&f,slot==2).unwrap();
        }
        let r=crate::render::Rect{x:4,y:4,w:48,h:48};
        tooltip(owner.0,"Monitor 2", &r,96,true,true).unwrap();
        let first=tip_window();
        let initial=check_tip(first,owner.0,false);
        tooltip(owner.0,"Monitor 2", &r,96,true,true).unwrap();
        assert_eq!(tip_window(),first);
        assert_eq!(check_tip(first,owner.0,false),initial);
        tooltip(owner.0,"Brightness: synthetic longer text €",&r,144,false,true).unwrap();
        assert_eq!(tip_window(),first);
        let changed=check_tip(first,owner.0,false);
        assert_ne!(changed,initial);
        tooltip(owner2.0,"Owned topmost", &r,96,true,true).unwrap();
        check_tip(tip_window(),owner2.0,true);
        hide_tooltip();
        assert!(HOVER_TIP.with(|t| t.borrow().is_none()));

        let process=unsafe{GetCurrentProcess()};
        let before=unsafe{GetGuiResources(process,GR_GDIOBJECTS)};
        for i in 0..24 {
            let owner=if i%2==0 {owner.0}else{owner2.0};
            tooltip(owner,&format!("Synthetic hover {i}"),&r,96,true,true).unwrap();
            let window=tip_window();
            check_tip(window,owner,i%2!=0);
            tooltip(owner,"Updated", &r,96,true,true).unwrap();
            assert_eq!(tip_window(),window);
            hide_tooltip();
            assert!(!unsafe{IsWindow(Some(window))}.as_bool());
        }
        let after=unsafe{GetGuiResources(process,GR_GDIOBJECTS)};
        if before>0 && after>0 { assert!(after<=before+2,"Tooltip GDI leak: {before} -> {after}"); }
        tooltip(owner.0,"Visible", &r,96,true,true).unwrap();
        let h=tip_window();
        tooltip(owner.0,"", &r,96,true,true).unwrap();
        assert!(!unsafe{IsWindow(Some(h))}.as_bool());
        assert_ne!(unsafe{GetForegroundWindow()},owner.0);
        assert_ne!(unsafe{GetForegroundWindow()},owner2.0);
    }
}

