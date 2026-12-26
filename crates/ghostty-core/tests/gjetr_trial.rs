//! gjetr trial: a surface whose program runs elsewhere (no pty, no child),
//! and N such surfaces or N bare main-thread terminals for their cost.
//! Run one test at a time (`--exact --nocapture --test-threads=1`) so the
//! process numbers belong to it.
#![cfg(not(target_vendor = "apple"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use ghostty_apprt::{
    action::{Action, Target},
    runtime_api::{CoreApp, CoreSurface, ExternalIo, RtApp, RtSurface, SurfaceId, Waker},
    structs::{Clipboard, ClipboardRequest, ContentScale, CursorPos, SurfaceSize},
};
use ghostty_config::config::Config;
use ghostty_core::{App, Surface};
use ghostty_input::{Key, KeyEvent, Mods, MouseButton, MouseButtonState, key::Action as KeyAction};
use ghostty_renderer::headless::Headless;

const W: u32 = 1200;
const H: u32 = 800;

struct NopWaker;
impl Waker for NopWaker {
    fn wake(&self) {}
}

/// What the terminal wrote, with the thread it was written from.
#[derive(Default)]
struct Sink(Mutex<Vec<(String, Vec<u8>, Instant)>>);
impl ExternalIo for Sink {
    fn write(&self, data: &[u8]) {
        let t = std::thread::current().name().unwrap_or("?").to_owned();
        self.0
            .lock()
            .unwrap()
            .push((t, data.to_vec(), Instant::now()));
    }
}
impl Sink {
    fn take(&self) -> Vec<(String, Vec<u8>, Instant)> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
    fn wait(&self, timeout: Duration) -> Vec<(String, Vec<u8>, Instant)> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if !self.0.lock().unwrap().is_empty() {
                std::thread::sleep(Duration::from_millis(20));
                return self.take();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        vec![]
    }
}

struct Rt {
    gl: Rc<Headless>,
    sink: Arc<Sink>,
    cursor: Cell<CursorPos>,
}
impl RtApp for Rt {
    fn perform_action(&self, _t: Target<SurfaceId>, _a: Action) -> bool {
        true
    }
}
impl RtSurface for Rt {
    fn close(&self, _p: bool) {}
    fn cgroup(&self) -> Option<String> {
        None
    }
    fn get_title(&self) -> Option<ghostty_os::osbytes::EncodedOs> {
        None
    }
    fn get_content_scale(&self) -> ContentScale {
        ContentScale { x: 1.0, y: 1.0 }
    }
    fn get_size(&self) -> SurfaceSize {
        SurfaceSize {
            width: W,
            height: H,
        }
    }
    fn get_cursor_pos(&self) -> CursorPos {
        self.cursor.get()
    }
    fn clipboard_request(&self, _c: Clipboard, _s: ClipboardRequest) -> bool {
        false
    }
    fn set_clipboard(&self, _c: Clipboard, _x: &[(String, Vec<u8>)], _f: bool) {}
    fn default_termio_env(&self) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        vec![]
    }
    fn gl_proc_address(&self, name: &str) -> *const std::ffi::c_void {
        self.gl.proc_address(name)
    }
    fn external_io(&self) -> Option<Arc<dyn ExternalIo>> {
        Some(self.sink.clone())
    }
}

fn config() -> Config {
    let mut c = Config::new_default();
    let args: Vec<String> = [
        "--linux-cgroup=never",
        "--shell-integration=none",
        "--config-default-files=false",
        "--cursor-style-blink=false",
    ]
    .map(String::from)
    .to_vec();
    c.load_iter(&mut ghostty_config::cli_args::VecIterator::new(args))
        .unwrap();
    c.finalize().unwrap();
    c
}

fn recording() -> Vec<u8> {
    let p = std::env::var("GJETR_RECORDING").unwrap_or_else(|_| {
        format!(
            "{}/code/worktrees/gjetr-terminal/fixtures/terminal/claude-code.bin",
            std::env::var("HOME").unwrap()
        )
    });
    std::fs::read(p).expect("the recording")
}

fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}
fn pss_kb() -> u64 {
    let s = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap();
    s.lines()
        .find(|l| l.starts_with("Pss:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap()
        .parse()
        .unwrap()
}
/// utime + stime of the whole process, in clock ticks.
fn cpu_ticks() -> u64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap();
    let f: Vec<&str> = s.rsplit(')').next().unwrap().split_whitespace().collect();
    f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap()
}
fn idle_cpu_percent(secs: u64, mut pump: impl FnMut()) -> f64 {
    let t0 = cpu_ticks();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        pump();
        std::thread::sleep(Duration::from_millis(16));
    }
    let ticks = cpu_ticks() - t0;
    ticks as f64 / 100.0 / start.elapsed().as_secs_f64() * 100.0
}

struct One {
    surface: Rc<Surface>,
    rt: Rc<Rt>,
}

fn open(app: &App, gl: &Rc<Headless>, id: SurfaceId) -> One {
    let rt = Rc::new(Rt {
        gl: gl.clone(),
        sink: Arc::default(),
        cursor: Cell::new(CursorPos { x: 0., y: 0. }),
    });
    let a: Rc<dyn RtApp> = rt.clone();
    let s: Rc<dyn RtSurface> = rt.clone();
    One {
        surface: app.create_surface(id, config(), a, s).unwrap(),
        rt,
    }
}

fn cell_pos(s: &Surface, col: u32, row: u32, fx: f32) -> CursorPos {
    let z = s.size();
    CursorPos {
        x: z.padding.left as f32 + (col as f32 + fx) * z.cell.width as f32,
        y: z.padding.top as f32 + (row as f32 + 0.5) * z.cell.height as f32,
    }
}

#[test]
fn a_external_backend() {
    let Ok(gl) = Headless::new() else {
        return eprintln!("SKIP: no EGL");
    };
    let gl = Rc::new(gl);
    gl.set_viewport(W as i32, H as i32);
    let app = App::new(Arc::new(NopWaker)).unwrap();
    let one = open(&app, &gl, 1);
    let s = &one.surface;
    println!("main thread: {:?}", std::thread::current().name());
    println!("threads with one surface: {}", threads());

    // In the terminal when feed returns.
    s.feed(b"hello world foo\r\nsecond line\r\n");
    let screen = s.lock_terminal().plain_string().unwrap();
    println!(
        "synchronous text: {}",
        screen.starts_with("hello world foo\nsecond line")
    );
    assert!(screen.starts_with("hello world foo"));

    // Replies.
    one.rt.sink.take();
    let t = Instant::now();
    s.feed(b"\x1b[6n\x1b[c");
    let sync = one.rt.sink.take();
    let later = one.rt.sink.wait(Duration::from_secs(2));
    println!("replies at return of feed: {sync:?}");
    for (th, b, at) in &later {
        println!(
            "reply on thread {th:?} after {:?}: {:?}",
            at.duration_since(t),
            String::from_utf8_lossy(b)
        );
    }

    // Drag-select "world".
    let none = Mods::default();
    let mv = |p: CursorPos| {
        one.rt.cursor.set(p);
        s.cursor_pos_callback(p, Some(none)).unwrap();
    };
    mv(cell_pos(s, 6, 0, 0.1));
    s.mouse_button_callback(MouseButtonState::Press, MouseButton::Left, none)
        .unwrap();
    for c in 6..=10 {
        mv(cell_pos(s, c, 0, 0.9));
    }
    s.mouse_button_callback(MouseButtonState::Release, MouseButton::Left, none)
        .unwrap();
    println!("selection: {:?}", s.selection_string());
    assert_eq!(s.selection_string().as_deref(), Some("world"));

    // A key.
    one.rt.sink.take();
    let ev = KeyEvent {
        action: KeyAction::Press,
        key: Key::KeyA,
        mods: none,
        consumed_mods: none,
        composing: false,
        utf8: b"a",
        unshifted_codepoint: 'a' as u32,
    };
    let t = Instant::now();
    s.key_callback(ev).unwrap();
    let sync = one.rt.sink.take();
    let later = one.rt.sink.wait(Duration::from_secs(2));
    println!("key at return: {sync:?}");
    for (th, b, at) in &later {
        println!(
            "key bytes on thread {th:?} after {:?}: {:?}",
            at.duration_since(t),
            String::from_utf8_lossy(b)
        );
    }

    // Claude Code's recording, whole.
    let rec = recording();
    let t = Instant::now();
    s.feed(&rec);
    println!("recording {} bytes fed in {:?}", rec.len(), t.elapsed());
    assert!(
        s.lock_terminal()
            .plain_string()
            .unwrap()
            .contains("Claude Code")
    );
}

fn many_a(n: u64) {
    let Ok(gl) = Headless::new() else {
        return eprintln!("SKIP: no EGL");
    };
    let gl = Rc::new(gl);
    gl.set_viewport(W as i32, H as i32);
    let rec = recording();
    let (pss0, th0) = (pss_kb(), threads());
    let app = App::new(Arc::new(NopWaker)).unwrap();
    let all: Vec<One> = (1..=n).map(|id| open(&app, &gl, id)).collect();
    for o in &all {
        o.surface.feed(&rec);
        // As a GTK main loop would between two reads from the host.
        app.tick(&*o.rt).unwrap();
    }
    // Let the renderer threads build their frames, then draw each once.
    let pump = || {
        app.tick(&*all[0].rt).unwrap();
    };
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(500) {
        pump();
        std::thread::sleep(Duration::from_millis(10));
    }
    for o in &all {
        o.surface.draw_frame(0).unwrap();
    }
    std::thread::sleep(Duration::from_millis(300));
    let (pss1, th1) = (pss_kb(), threads());
    let cpu = idle_cpu_percent(5, pump);
    println!(
        "A n={n}: threads {th0}->{th1} (+{} per surface), PSS {pss0}->{pss1} kB ({} kB per surface), idle CPU {cpu:.2}%",
        (th1 - th0) as u64 / n,
        (pss1 - pss0) / n
    );
    for o in &all {
        o.surface.occlusion_callback(false).unwrap();
    }
    std::thread::sleep(Duration::from_millis(500));
    let pss2 = pss_kb();
    let cpu = idle_cpu_percent(5, pump);
    println!(
        "A n={n} occluded: threads {}, PSS {pss2} kB ({} kB per surface), idle CPU {cpu:.2}%",
        threads(),
        (pss2 - pss0) / n
    );
}

#[test]
fn a_many_1() {
    many_a(1);
}
#[test]
fn a_many_3() {
    many_a(3);
}
#[test]
fn a_many_20() {
    many_a(20);
}

// ---------------------------------------------------------------------------
// B's seed: no core, no threads; terminal + termio's stream handler + one
// renderer each, one shared font grid.

mod b {
    use std::sync::Arc;

    use ghostty_apprt::surface::Message as SurfaceMessage;
    use ghostty_config::{
        config::Config,
        types_b::{ClipboardAccess, OSCColorReportFormat},
    };
    use ghostty_datastruct::blocking_queue::Timeout;
    use ghostty_font::{
        SharedGridSet, face::DesiredSize, shared_grid_set::DerivedConfig as FontConfig,
    };
    use ghostty_renderer::{
        CellSize, DerivedConfig, OpenGL, Padding, Renderer, ScreenSize, Size, State,
        generic::NullHost, options::Options, state::SharedState,
    };
    use ghostty_terminal::{
        cursor::Style as CursorStyle,
        terminal::{Options as TermOptions, Terminal},
    };
    use ghostty_termio::{
        Mailbox, Message, SurfaceMailbox, Wakeup,
        stream_handler::{HandlerOptions, HandlerState, TerminalStream},
    };

    #[derive(Default)]
    pub struct Rec(pub std::sync::Mutex<Vec<SurfaceMessage>>);
    impl SurfaceMailbox for Rec {
        fn push(&self, msg: SurfaceMessage, _t: Timeout) -> usize {
            let mut v = self.0.lock().unwrap();
            v.push(msg);
            v.len()
        }
    }

    pub struct Bare {
        pub state: SharedState,
        pub stream: TerminalStream,
        pub mailbox: Mailbox,
        pub surface: Arc<Rec>,
        pub renderer: Renderer,
    }

    impl Bare {
        pub fn feed(&mut self, bytes: &[u8]) {
            let mut st = self.state.lock().unwrap();
            self.stream.process(&mut st.terminal, bytes).unwrap();
        }
        pub fn written(&self) -> Vec<u8> {
            let mut out = vec![];
            while let Some(m) = self.mailbox.pop() {
                if let Message::Write(w) = m {
                    out.extend_from_slice(w.slice());
                }
            }
            out
        }
    }

    pub fn open(
        fonts: &SharedGridSet,
        c: &Config,
        gl: &ghostty_renderer::headless::Headless,
    ) -> Bare {
        let size_pts = DesiredSize {
            points: c.font_size,
            xdpi: 96,
            ydpi: 96,
        };
        let (_, font) = fonts.ref_(&FontConfig::new(c), size_pts).unwrap();
        let cell = font.cell_size();
        let size = Size {
            screen: ScreenSize {
                width: super::W,
                height: super::H,
            },
            cell: CellSize {
                width: cell.width,
                height: cell.height,
            },
            padding: Padding {
                top: 14,
                bottom: 14,
                left: 14,
                right: 14,
            },
        };
        let g = size.grid();
        let mut term = Terminal::new(TermOptions {
            max_scrollback: 10_000_000,
            ..TermOptions::new(g.columns, g.rows)
        })
        .unwrap();
        term.colors.background =
            ghostty_vt::color::DynamicRgb::init(c.background.to_terminal_rgb());
        term.colors.foreground =
            ghostty_vt::color::DynamicRgb::init(c.foreground.to_terminal_rgb());
        let mailbox = Mailbox::new().unwrap();
        let surface = Arc::new(Rec::default());
        let stream = TerminalStream::new(HandlerState::new(HandlerOptions {
            size,
            termio_mailbox: mailbox.clone(),
            surface_mailbox: surface.clone(),
            renderer_wakeup: Wakeup::new().unwrap(),
            default_cursor_style: CursorStyle::Block,
            default_cursor_blink: None,
            enquiry_response: vec![],
            osc_color_report_format: OSCColorReportFormat::Bit16,
            clipboard_write: ClipboardAccess::Allow,
        }));
        let mut api = OpenGL::init(c.alpha_blending);
        api.prepare_context(|n| gl.proc_address(n)).unwrap();
        let renderer = Renderer::new(
            Options {
                config: DerivedConfig::new(c).unwrap(),
                font_grid: font,
                size,
                host: Arc::new(NullHost),
            },
            api,
        )
        .unwrap();
        Bare {
            state: State::new(term).into_shared(),
            stream,
            mailbox,
            surface,
            renderer,
        }
    }
}

fn many_b(n: u64) {
    let Ok(gl) = Headless::new() else {
        return eprintln!("SKIP: no EGL");
    };
    gl.set_viewport(W as i32, H as i32);
    let rec = recording();
    let c = config();
    let (pss0, th0) = (pss_kb(), threads());
    let fonts = ghostty_font::SharedGridSet::new().unwrap();
    let mut all: Vec<b::Bare> = (0..n).map(|_| b::open(&fonts, &c, &gl)).collect();
    for x in &mut all {
        x.feed(&rec);
        x.written();
        x.renderer.update_frame(&x.state, true).unwrap();
        x.renderer.draw_frame(true).unwrap();
    }
    // Replies, synchronously.
    let x = &mut all[0];
    x.feed(b"\x1b[6n\x1b[c\x1b]11;?\x1b\\");
    println!(
        "B replies at return of feed: {:?}",
        String::from_utf8_lossy(&x.written())
    );
    x.feed(b"\x1b]2;a title\x07\x1b]7;file://h/tmp\x07\x07");
    println!(
        "B surface messages: {:?}",
        x.surface.0.lock().unwrap().len()
    );
    std::thread::sleep(Duration::from_millis(300));
    let (pss1, th1) = (pss_kb(), threads());
    let cpu = idle_cpu_percent(5, || {});
    println!(
        "B n={n}: threads {th0}->{th1}, PSS {pss0}->{pss1} kB ({} kB per terminal), idle CPU {cpu:.2}%",
        (pss1 - pss0) / n
    );
}

#[test]
fn b_many_1() {
    many_b(1);
}
#[test]
fn b_many_3() {
    many_b(3);
}
#[test]
fn b_many_20() {
    many_b(20);
}

/// One feed whose surface messages overflow the app mailbox (64), on the
/// thread that drains it.
#[test]
fn a_one_feed_many_titles() {
    let Ok(gl) = Headless::new() else {
        return eprintln!("SKIP: no EGL");
    };
    let gl = Rc::new(gl);
    gl.set_viewport(W as i32, H as i32);
    let app = App::new(Arc::new(NopWaker)).unwrap();
    let one = open(&app, &gl, 1);
    app.tick(&*one.rt).unwrap();
    let titles: Vec<u8> = (0..100)
        .flat_map(|i| format!("\x1b]2;title {i}\x07").into_bytes())
        .collect();
    println!("feeding 100 titles in one call");
    one.surface.feed(&titles);
    println!("returned");
}
