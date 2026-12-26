#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod protocol;
mod speaker;
mod win;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use slint::{ComponentHandle, LogicalSize, Model, ModelRc, PhysicalPosition, Timer, TimerMode, VecModel};
use speaker::{Link, Msg, Snapshot, Speaker};
use tray_icon::{MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{HWND, RECT};

slint::include_modules!();

const WIDTH: f32 = 340.0;
const GAP: i32 = 12;

struct State {
    last: Snapshot,
    before_mute: u8,
    visible: bool,
    hidden_at: Instant,
    /// 닫히는 움직임이 끝나면 숨긴다
    closing: Rc<Timer>,
    /// 마지막으로 누른 트레이 아이콘의 가로 가운데 (화면 픽셀)
    tray_x: Option<f64>,
    tray: Option<TrayIcon>,
    /// 지금 트레이에 그려진 모습 (연결됨, 밝은 작업 표시줄)
    tray_look: Option<(bool, bool)>,
    tray_tip: String,
}

thread_local! {
    /// 화면 스레드에서만 쓰는 것들 (트레이 콜백이 이벤트 루프를 거쳐 여기로 온다)
    static SHELL: RefCell<Option<Shell>> = const { RefCell::new(None) };
}

#[derive(Clone)]
struct Shell {
    app: slint::Weak<App>,
    state: Rc<RefCell<State>>,
    bands: Rc<VecModel<Band>>,
    speaker: std::sync::mpsc::Sender<Msg>,
}

fn on_ui(f: impl FnOnce(Shell) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(shell) = SHELL.with_borrow(Clone::clone) {
            f(shell);
        }
    });
}

impl Shell {
    fn send(&self, msg: Msg) {
        let _ = self.speaker.send(msg);
    }

    /// 화면 오른쪽 아래(트레이 위)에 맞춘다. 크기가 바뀌어도 아래가 고정된다
    fn place(&self) {
        let Some(app) = self.app.upgrade() else { return };
        let (window, area) = (app.window(), win::work_area());
        let (scale, height) = (window.scale_factor(), app.get_want_height());
        window.set_size(LogicalSize::new(WIDTH, height));
        window.set_position(PhysicalPosition::new(
            area.right - (WIDTH * scale) as i32 - GAP,
            area.bottom - (height * scale) as i32 - GAP,
        ));
    }

    /// 창이 숨어 있을 때 뒤 화면을 뜬다. 창이 커져도 아래가 고정이라 가장 큰 높이로 한 번이면 된다
    fn take_backdrop(&self, app: &App) {
        let (scale, area) = (app.window().scale_factor(), win::work_area());
        let (right, bottom) = (area.right - GAP, area.bottom - GAP);
        let rect = RECT {
            left: right - (WIDTH * scale) as i32,
            top: bottom - (app.get_tallest() * scale) as i32,
            right,
            bottom,
        };
        if let Some((w, h, rgb)) = win::backdrop(rect, scale) {
            app.set_backdrop(slint::Image::from_rgb8(slint::SharedPixelBuffer::clone_from_slice(&rgb, w, h)));
        }
    }

    fn open(&self) {
        let Some(app) = self.app.upgrade() else { return };
        let closing = self.state.borrow().closing.clone();
        app.set_settings(false);
        app.set_autostart(win::autostart());
        app.set_motion(win::animations());
        self.place();
        // 닫히는 중이면 아직 화면에 있으니 배경을 다시 뜨지 않는다 (자기 자신이 찍힌다)
        if closing.running() {
            closing.stop();
        } else {
            self.take_backdrop(&app);
        }
        self.refresh_tray();
        let (scale, right) = (app.window().scale_factor(), win::work_area().right - GAP);
        let from_right = self.state.borrow().tray_x.map_or(0.0, |x| (right as f64 - x) as f32 / scale);
        app.set_anchor(WIDTH - from_right);
        self.state.borrow_mut().visible = true;
        app.window().with_winit_window(|w| {
            w.set_visible(true);
            w.focus_window();
        });
        app.set_shown(true);
    }

    fn close(&self) {
        let Some(app) = self.app.upgrade() else { return };
        let closing = {
            let mut state = self.state.borrow_mut();
            if !state.visible {
                return;
            }
            state.visible = false;
            state.hidden_at = Instant::now();
            state.closing.clone()
        };
        self.fold(&app, &closing);
    }

    /// 접히고 투명해진 다음 숨긴다. 숨길 때 투명해야 다음에 열 때 옛 화면이 번쩍이지 않는다
    fn fold(&self, app: &App, closing: &Timer) {
        app.set_shown(false);
        let weak = self.app.clone();
        let wait = if app.get_motion() { 240 } else { 30 };
        closing.start(TimerMode::SingleShot, Duration::from_millis(wait), move || {
            if let Some(app) = weak.upgrade() {
                app.window().with_winit_window(|w| w.set_visible(false));
            }
        });
    }

    /// 트레이를 누르면 창이 먼저 포커스를 잃고 닫힌다. 그때 다시 열지 않는다
    fn toggle(&self) {
        let (visible, hidden_at) = { let s = self.state.borrow(); (s.visible, s.hidden_at) };
        if visible {
            self.close();
        } else if hidden_at.elapsed() > Duration::from_millis(300) {
            self.open();
        }
    }

    fn toggle_mute(&self) {
        let state = self.state.borrow();
        if let Some(v) = state.last.volume {
            self.send(Msg::Volume(if v.level == 0 { state.before_mute } else { 0 }));
        }
    }

    fn render(&self, s: Snapshot) {
        let Some(app) = self.app.upgrade() else { return };
        app.set_connected(s.link == Link::Connected);
        app.set_off(s.link == Link::Off);
        app.set_problem(s.problem.clone().unwrap_or_default().into());
        app.set_firmware(s.firmware.clone().unwrap_or_default().into());
        if let Some(v) = s.volume {
            app.set_volume(v.level as i32);
            app.set_volume_max(v.max as i32);
        }
        if let Some(sound) = &s.sound {
            app.set_mode(sound.mode as i32);
        }
        if let Some(eq) = &s.eq {
            app.set_eq_flat(eq.bands.iter().all(|b| b.gain == 6));
            for (i, b) in eq.bands.iter().enumerate() {
                let name = if b.hz >= 1000 { format!("{}k", b.hz / 1000) } else { b.hz.to_string() };
                let band = Band { name: name.into(), gain: b.gain as i32 };
                // 바뀐 칸만 고친다 — 통째로 갈면 끌던 막대가 새로 만들어져 끊긴다
                match self.bands.row_data(i) {
                    None => self.bands.push(band),
                    Some(old) if old != band => self.bands.set_row_data(i, band),
                    _ => {}
                }
            }
        }
        let mut state = self.state.borrow_mut();
        if let Some(v) = s.volume.filter(|v| v.level > 0) {
            state.before_mute = v.level;
        }
        state.last = s;
        drop(state);
        self.refresh_tray();
    }

    /// 바뀐 것만 다시 그린다
    fn refresh_tray(&self) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let Some(tray) = &state.tray else { return };
        let look = (state.last.link == Link::Connected, win::light_taskbar());
        if state.tray_look != Some(look) {
            let _ = tray.set_icon(win::speaker_icon(look.0, look.1));
            state.tray_look = Some(look);
        }
        let tip = state.last.volume.map_or("MR4 MKII".into(), |v| format!("MR4 MKII  {}", v.level));
        if state.tray_tip != tip {
            let _ = tray.set_tooltip(Some(&tip));
            state.tray_tip = tip;
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let demo = if cfg!(debug_assertions) { std::env::var("EDIFIER_DEMO").ok() } else { None };
    // 시험 화면은 쓰고 있는 앱과 따로 띄운다
    if demo.is_none() && !win::first_instance(|| on_ui(|s| s.open())) {
        return Ok(());
    }
    // 작은 창 하나라 CPU 로 그려도 충분하고, OpenGL 보다 메모리를 절반만 쓴다
    slint::BackendSelector::new().backend_name("winit".into()).renderer_name("software".into()).select()?;
    let demo_mode = demo.is_some();
    let app = App::new()?;
    let mut speaker = Speaker::start(|s| on_ui(|shell| shell.render(s)));
    let bands = Rc::new(VecModel::default());
    app.set_bands(ModelRc::from(bands.clone()));
    let shell = Shell {
        app: app.as_weak(),
        state: Rc::new(RefCell::new(State {
            last: Snapshot::default(),
            before_mute: 1,
            visible: false,
            hidden_at: Instant::now(),
            closing: Rc::default(),
            tray_x: None,
            tray: None,
            tray_look: None,
            tray_tip: String::new(),
        })),
        bands,
        speaker: speaker.tx.clone(),
    };
    SHELL.set(Some(shell.clone()));

    let s = shell.clone();
    app.on_set_volume(move |v| s.send(Msg::Volume(v as u8)));
    let s = shell.clone();
    app.on_nudge_volume(move |d| s.send(Msg::Nudge(d)));
    let s = shell.clone();
    app.on_toggle_mute(move || s.toggle_mute());
    let s = shell.clone();
    app.on_pick_mode(move |m| s.send(Msg::Mode(m as u8)));
    let s = shell.clone();
    app.on_set_band(move |i, gain| {
        let mut gains: Vec<u8> = s.bands.iter().map(|b| b.gain as u8).collect();
        if gains[i as usize] != gain as u8 {
            gains[i as usize] = gain as u8;
            s.send(Msg::Eq(gains));
        }
    });
    let s = shell.clone();
    app.on_reset_eq(move || s.send(Msg::Eq(vec![6; s.bands.row_count()])));
    let s = shell.clone();
    app.on_set_link(move |on| s.send(Msg::Enable(on)));
    let weak = app.as_weak();
    app.on_set_autostart(move |on| {
        win::set_autostart(on);
        weak.unwrap().set_autostart(win::autostart());
    });
    let s = shell.clone();
    app.on_dismiss(move || s.close());
    app.on_quit(|| drop(slint::quit_event_loop()));
    let s = shell.clone();
    app.on_resized(move || s.place());
    let s = shell.clone();
    app.window().on_winit_window_event(move |_, event| {
        if matches!(event, WindowEvent::Focused(false)) && !demo_mode {
            s.close();
        }
        EventResult::Propagate
    });

    TrayIconEvent::set_event_handler(Some(|e| {
        if let TrayIconEvent::Click { button_state: MouseButtonState::Up, rect, .. } = e {
            let x = rect.position.x + rect.size.width as f64 / 2.0;
            on_ui(move |s| {
                s.state.borrow_mut().tray_x = Some(x);
                s.toggle();
            });
        }
    }));

    // 창은 한 번 만들어 두고 숨겼다 보인다. 준비가 끝날 때까지는 화면 밖에 둔다
    app.window().set_position(PhysicalPosition::new(-10000, -10000));
    app.show()?;
    let (s, open) = (shell.clone(), !std::env::args().any(|a| a == "--tray"));
    slint::spawn_local(async move {
        let app = s.app.unwrap();
        // 창 핸들은 이벤트 루프가 돈 뒤에야 생긴다
        if let Ok(w) = app.window().winit_window().await {
            if let Ok(RawWindowHandle::Win32(h)) = w.window_handle().map(|h| h.as_raw()) {
                win::make_flyout(HWND(h.hwnd.get() as _));
            }
        }
        s.state.borrow_mut().tray = TrayIconBuilder::new().build().ok();
        s.refresh_tray();
        // 화면 밖에서 한 번 그려 글꼴을 준비해 둔다. 처음 열 때도 움직임이 끊기지 않는다
        let opener = s.clone();
        let closing = s.state.borrow().closing.clone();
        s.fold(&app, &closing);
        if open {
            Timer::single_shot(Duration::from_millis(260), move || opener.open());
        }
        if let Some(demo) = demo {
            // 진짜 스피커 스레드가 처음 보내는 상태보다 늦게
            Timer::single_shot(Duration::from_millis(500), move || show_demo(&s, &demo));
        }
    })?;
    slint::run_event_loop_until_quit()?;

    SHELL.set(None);
    shell.state.borrow_mut().tray = None;
    speaker.stop();
    Ok(())
}

/// 스피커 없이 화면만 본다 (디버그 빌드에서 EDIFIER_DEMO=monitor|custom|settings|problem|search|off)
fn show_demo(shell: &Shell, name: &str) {
    use protocol::{Band as B, Eq, Sound, Volume};
    shell.send(Msg::Quit);
    let hz = [62, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];
    let gains = [9, 8, 7, 6, 6, 5, 6, 7, 12];
    let connected = Snapshot {
        link: Link::Connected,
        volume: Some(Volume { level: 12, max: 30 }),
        sound: Some(Sound { mode: if name == "custom" { 2 } else { 0 }, tuning: [0; 6] }),
        eq: Some(Eq { slot: 1, bands: (0..9).map(|i| B { index: i as u8, hz: hz[i], gain: gains[i] }).collect() }),
        firmware: Some("1.0.1".into()),
        ..Default::default()
    };
    shell.render(match name {
        "problem" => Snapshot { problem: Some("스피커 전원과 다른 기기 연결을 확인하십시오".into()), ..Default::default() },
        "off" => Snapshot { link: Link::Off, ..Default::default() },
        "search" => Snapshot::default(),
        _ => connected,
    });
    shell.app.unwrap().set_settings(name == "settings");
}
