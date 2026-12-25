//! Windows API 를 직접 쓰는 것들: 유리 창, 트레이 아이콘, 자동 실행, 중복 실행 막기

use std::ffi::c_void;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

/// Alt+Tab 과 작업 표시줄에서 빼고, 모서리는 화면 쪽에서 직접 둥글린다
pub fn make_flyout(hwnd: HWND) {
    fn set(hwnd: HWND, attribute: DWMWINDOWATTRIBUTE, value: i32) {
        let _ = unsafe { DwmSetWindowAttribute(hwnd, attribute, &value as *const i32 as *const c_void, 4) };
    }
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & !(WS_EX_APPWINDOW.0 as isize);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_TOOLWINDOW.0 as isize);
    }
    set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
    set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND.0);
}

const BLUR: f32 = 20.0;
const SATURATION: f32 = 1.4;
/// 줄여서 흐리게 해도 결과가 같고 훨씬 싸다
const SHRINK: i32 = 4;

/// 창이 놓일 자리의 화면을 CSS `blur(20px) saturate(1.4)` 처럼 만든다 (가로, 세로, RGB).
/// Windows 기본 아크릴은 흐림 정도를 못 정하고 모서리가 8 로 고정이라 직접 그린다
pub fn backdrop(area: RECT, scale: f32) -> Option<(u32, u32, Vec<u8>)> {
    let sigma = BLUR * scale / SHRINK as f32;
    let reach = (sigma * 3.0).ceil() as i32;
    let screen = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    // 가장자리 색이 창 바깥에서도 번져 오도록 둘레까지 뜬다. 화면 밖은 끝 색을 늘인다
    let pad = |room: i32| (room / SHRINK).clamp(0, reach);
    let (left, top) = (pad(area.left), pad(area.top));
    let (right, bottom) = (pad(screen.0 - area.right), pad(screen.1 - area.bottom));
    let (out_w, out_h) = ((area.right - area.left) / SHRINK, (area.bottom - area.top) / SHRINK);
    let (w, h) = (left + out_w + right, top + out_h + bottom);
    let pixels = grab(area.left - left * SHRINK, area.top - top * SHRINK, w, h)?;
    let pixels = blur(&blur(&pixels, w, h, sigma, reach), h, w, sigma, reach);
    let mut rgb = Vec::with_capacity((out_w * out_h * 3) as usize);
    for y in top..top + out_h {
        for x in left..left + out_w {
            rgb.extend(saturate(pixels[(y * w + x) as usize], SATURATION).map(|c| c.round() as u8));
        }
    }
    Some((out_w as u32, out_h as u32, rgb))
}

/// 화면 일부를 1/SHRINK 크기로 뜬다
fn grab(x: i32, y: i32, w: i32, h: i32) -> Option<Vec<[f32; 3]>> {
    let mut pixels = None;
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let mut bits: *mut c_void = std::ptr::null_mut();
        if let Ok(bitmap) = CreateDIBSection(Some(dc), &bitmap_info(w, h), DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(dc, bitmap.into());
            SetStretchBltMode(dc, HALFTONE);
            if StretchBlt(dc, 0, 0, w, h, Some(screen), x, y, w * SHRINK, h * SHRINK, SRCCOPY).as_bool() {
                let _ = GdiFlush();
                let raw = std::slice::from_raw_parts(bits as *const [u8; 4], (w * h) as usize);
                pixels = Some(raw.iter().map(|p| [p[2] as f32, p[1] as f32, p[0] as f32]).collect());
            }
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
        }
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
    }
    pixels
}

/// 가로로 흐리게 하고 가로세로를 바꿔 돌려준다. 두 번 부르면 원래 방향의 가우시안 블러
fn blur(pixels: &[[f32; 3]], w: i32, h: i32, sigma: f32, reach: i32) -> Vec<[f32; 3]> {
    let kernel: Vec<f32> = (-reach..=reach).map(|i| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp()).collect();
    let total: f32 = kernel.iter().sum();
    let mut out = vec![[0.0; 3]; pixels.len()];
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0.0; 3];
            for (k, i) in kernel.iter().zip(-reach..) {
                let p = pixels[(y * w + (x + i).clamp(0, w - 1)) as usize];
                for c in 0..3 {
                    sum[c] += p[c] * k / total;
                }
            }
            out[(x * h + y) as usize] = sum;
        }
    }
    out
}

/// CSS saturate()
fn saturate([r, g, b]: [f32; 3], s: f32) -> [f32; 3] {
    let grey = 0.213 * r + 0.715 * g + 0.072 * b;
    [r, g, b].map(|c| (grey + (c - grey) * s).clamp(0.0, 255.0))
}

fn bitmap_info(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// 작업 표시줄을 뺀 화면 영역. 자동 숨김이면 작업 영역에 안 빠져 있어서 그 높이를 직접 뺀다
pub fn work_area() -> RECT {
    let (mut area, mut bar) = (RECT::default(), RECT::default());
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA, 0, Some(&mut area as *mut RECT as *mut c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        if let Ok(taskbar) = FindWindowW(w!("Shell_TrayWnd"), None)
            && GetWindowRect(taskbar, &mut bar).is_ok()
            && bar.right - bar.left > bar.bottom - bar.top
        {
            area.bottom = area.bottom.min(GetSystemMetrics(SM_CYSCREEN) - (bar.bottom - bar.top));
        }
    }
    area
}

/// Windows 설정의 "애니메이션 효과"가 켜져 있는지
pub fn animations() -> bool {
    let mut on = windows::core::BOOL(1);
    let _ = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as *mut c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
    };
    on.as_bool()
}

/// 작업 표시줄이 밝으면 true — 트레이 아이콘을 검게 그려야 한다
pub fn light_taskbar() -> bool {
    read_dword(w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), w!("SystemUsesLightTheme")) == Some(1)
}

/// 트레이의 스피커. 연결이 없으면 흐리다. 트레이가 쓰는 크기 그대로 그려서 다시 줄며 뭉개지지 않는다
pub fn speaker_icon(connected: bool, light: bool) -> Option<tray_icon::Icon> {
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as usize;
    let (ink, strength) = (if light { 0 } else { 255 }, if connected { 1.0 } else { 0.45 });
    let rgba = speaker_mask(size).into_iter().flat_map(|a| [ink, ink, ink, (a * strength * 255.0).round() as u8]).collect();
    tray_icon::Icon::from_rgba(rgba, size as u32, size as u32).ok()
}

/// 16 칸 기준 9x14 스피커가 칸마다 덮는 비율 (0~1). 원의 중심은 칸 한가운데라 또렷하다
fn speaker_mask(size: usize) -> Vec<f32> {
    const STEPS: usize = 8;
    let circle = |x: f32, y: f32, cy: f32, r: f32| (x - 7.5).hypot(y - cy) < r;
    let inside = |x: f32, y: f32| {
        let (dx, dy) = (((x - 7.5).abs() - 2.3).max(0.0), ((y - 8.0).abs() - 4.8).max(0.0));
        let ring = circle(x, y, 10.5, 3.1) && !circle(x, y, 10.5, 1.1);
        dx.hypot(dy) < 2.2 && !circle(x, y, 4.5, 1.5) && !ring
    };
    let at = |cell: usize, step: usize| (cell as f32 + (step as f32 + 0.5) / STEPS as f32) * 16.0 / size as f32;
    (0..size * size)
        .map(|i| {
            let hits = (0..STEPS * STEPS).filter(|s| inside(at(i % size, s % STEPS), at(i / size, s / STEPS))).count();
            hits as f32 / (STEPS * STEPS) as f32
        })
        .collect()
}

fn read_dword(key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let (mut value, mut size) = (0u32, 4u32);
    let status = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_DWORD, None, Some(&mut value as *mut u32 as *mut c_void), Some(&mut size))
    };
    (status == ERROR_SUCCESS).then_some(value)
}

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_NAME: PCWSTR = w!("EdifierControl");

pub fn autostart() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, RUN_NAME, RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS }
}

pub fn set_autostart(on: bool) {
    unsafe {
        if !on {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, RUN_NAME);
        } else if let Ok(exe) = std::env::current_exe() {
            let command = HSTRING::from(format!("\"{}\" --tray", exe.display()));
            let bytes = (command.len() as u32 + 1) * 2;
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN, RUN_NAME, REG_SZ.0, Some(command.as_ptr() as *const c_void), bytes);
        }
    }
}

/// 첫 실행이면 true. 이미 켜져 있으면 그쪽 창을 열게 하고 false
pub fn first_instance(on_reopen: impl Fn() + Send + 'static) -> bool {
    unsafe {
        let Ok(event) = CreateEventW(None, false, false, w!("EdifierControl.MR4MK2.Rust")) else { return true };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = SetEvent(event);
            return false;
        }
        let event = event.0 as usize;
        std::thread::spawn(move || {
            while WaitForSingleObject(HANDLE(event as *mut c_void), INFINITE) == WAIT_OBJECT_0 {
                on_reopen();
            }
        });
    }
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn blur_keeps_flat_colour_and_spreads_an_edge() {
        let flat = vec![[90.0, 40.0, 10.0]; 40 * 20];
        let out = super::blur(&super::blur(&flat, 40, 20, 5.0, 15), 20, 40, 5.0, 15);
        assert!(out.iter().all(|p| (p[0] - 90.0).abs() < 0.1 && (p[2] - 10.0).abs() < 0.1));
        let edge: Vec<[f32; 3]> = (0..60 * 4).map(|i| [if i % 60 < 30 { 0.0 } else { 200.0 }; 3]).collect();
        let out = super::blur(&super::blur(&edge, 60, 4, 5.0, 15), 4, 60, 5.0, 15);
        // 경계에서 시그마만큼 떨어지면 약 16%
        assert!((out[25][0] / 200.0 - 0.18).abs() < 0.03, "{}", out[25][0]);
        assert_eq!(super::saturate([100.0; 3], 1.4).map(f32::round), [100.0; 3]);
    }

    #[test]
    fn speaker_is_14_tall_with_open_drivers() {
        let mask = super::speaker_mask(16);
        let rows: Vec<usize> = (0..16).filter(|y| (0..16).any(|x| mask[y * 16 + x] > 0.5)).collect();
        assert_eq!((rows[0], rows.len()), (1, 14));
        let at = |x: usize, y: usize| mask[y * 16 + x];
        assert_eq!((at(7, 4), at(5, 10), at(7, 10), at(3, 8)), (0.0, 0.0, 1.0, 1.0));
        assert_eq!(super::speaker_mask(32).len(), 32 * 32);
    }
}
