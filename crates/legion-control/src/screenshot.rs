//! `--screenshot <page>`: render a page at exactly W×H to PNG (the pictures in docs/screenshots,
//! visual checks).
//!
//! GTK only produces render nodes for mapped widgets, so the page must live in a mapped
//! toplevel. To keep anything from appearing on the user's screen, the default (`auto`) backend
//! re-runs this program against a private `gtk4-broadwayd` display (an in-memory display server
//! shipped with GTK) and waits for it. Without broadwayd, or with `--backend native`, the page is
//! rendered on the current display inside a fully transparent 1×1 window.
//!
//! Inside the rendering process the view sits in [`Host`], which allocates it at exactly W×H no
//! matter how large the window is, so breakpoints see the requested width. Once laid out, the view
//! is captured with `GtkWidgetPaintable` and rendered with the Cairo GSK renderer.

use std::{
    cell::Cell,
    net::TcpListener,
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Child, Command, ExitCode, Stdio},
    rc::Rc,
    time::{Duration, Instant},
};

use adw::prelude::*;
use gtk::{glib, graphene, gsk, subclass::prelude::*};

use crate::{
    cli::{Args, Backend, Screenshot},
    data::Controller,
    pages::Place,
    window::{MainView, NARROW, NARROW_MAX_WIDTH},
};

/// Set in the environment of the re-executed rendering process.
const CHILD_ENV: &str = "LEGION_CONTROL_SCREENSHOT_CHILD";
const BROADWAYD: &str = "gtk4-broadwayd";

/// Parent side: runs the rendering in a private broadway display when possible.
/// Returns `None` when the caller should render in-process instead.
pub fn run_isolated(shot: &Screenshot) -> Option<ExitCode> {
    if std::env::var_os(CHILD_ENV).is_some() || shot.backend == Backend::Native {
        return None;
    }
    let Some(broadwayd) = find_in_path(BROADWAYD) else {
        if shot.backend == Backend::Broadway {
            eprintln!("legion-control: {BROADWAYD} not found in PATH");
            return Some(ExitCode::FAILURE);
        }
        tracing::warn!("{BROADWAYD} not found, rendering on the current display");
        return None;
    };
    let mut server = match start_broadway(&broadwayd) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("legion-control: could not start {BROADWAYD}: {e}");
            return Some(ExitCode::FAILURE);
        }
    };
    let status = Command::new(std::env::current_exe().ok()?)
        .args(std::env::args_os().skip(1))
        .env(CHILD_ENV, "1")
        .env("GDK_BACKEND", "broadway")
        .env("BROADWAY_DISPLAY", format!(":{}", server.display))
        .status();
    let _ = server.child.kill();
    let _ = server.child.wait();
    // Killed, broadwayd leaves its socket behind.
    let _ = std::fs::remove_file(&server.socket);
    Some(match status {
        Ok(s) if s.success() => ExitCode::SUCCESS,
        Ok(s) => ExitCode::from(s.code().unwrap_or(1).clamp(1, 255) as u8),
        Err(e) => {
            eprintln!("legion-control: {e}");
            ExitCode::FAILURE
        }
    })
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|dir| PathBuf::from(dir).join(name))
        .find(|p| p.is_file())
}

struct Broadway {
    child: Child,
    display: u32,
    socket: PathBuf,
}

/// Starts broadwayd on the first free display number, HTTP bound to a free loopback port.
fn start_broadway(bin: &PathBuf) -> std::io::Result<Broadway> {
    let runtime = glib::user_runtime_dir();
    for display in 70..100u32 {
        // broadwayd listens on "<runtime dir>/broadway<N+1>.socket"; GDK derives the same path.
        let socket = runtime.join(format!("broadway{}.socket", display + 1));
        if UnixStream::connect(&socket).is_ok() {
            continue; // display taken by someone else
        }
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let mut child = Command::new(bin)
            .arg(format!(":{display}"))
            .args(["--address", "127.0.0.1", "--port", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if child.try_wait()?.is_some() {
                break; // could not listen; try the next display
            }
            if UnixStream::connect(&socket).is_ok() {
                return Ok(Broadway {
                    child,
                    display,
                    socket,
                });
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    Err(std::io::Error::other("no free broadway display"))
}

/// Rendering side: builds the page, waits until it is laid out and painted, writes the PNG and
/// quits the application.
///
/// `failed` is set when no PNG could be written, for the process exit status.
pub fn render(
    app: &adw::Application,
    place: Place,
    shot: Screenshot,
    args: &Args,
    failed: Rc<Cell<bool>>,
) {
    if let Some(settings) = gtk::Settings::default() {
        // Animations would capture the knob of a toggle half-way.
        settings.set_gtk_enable_animations(false);
        // Fixed font rendering so screenshots do not depend on the user's GTK settings: the
        // app's unhinted outlines (see `style::init_font_rendering`) with grayscale antialiasing.
        settings.set_gtk_font_rendering(gtk::FontRendering::Manual);
        settings.set_gtk_hint_font_metrics(false);
        settings.set_gtk_xft_antialias(1);
        settings.set_gtk_xft_hinting(0);
        settings.set_gtk_xft_hintstyle(Some("hintnone"));
        settings.set_gtk_xft_rgba(Some("none"));
    }
    let ctrl = if args.demo {
        Controller::demo(args.service_down)
    } else {
        Controller::live()
    };
    // Asked for already now: the page shows only once everything has been read.
    ctrl.open_tile(args.tile);
    ctrl.show_details(true);
    let view = MainView::new(&ctrl, shot.chrome);
    view.show(place);
    // The breakpoint gives it while the first frame is laid out, too late for the style of the one
    // frame that broadway paints.
    if f64::from(shot.width) <= NARROW_MAX_WIDTH {
        view.root.add_css_class(NARROW);
    }
    if let Some(scene) = args.scene {
        ctrl.demo_scene(scene);
    }

    // On the user's own display, keep the window invisible: 1×1, transparent, and the host
    // renders the page without drawing it (see `Host`).
    let native = std::env::var_os(CHILD_ENV).is_none();
    let host = Host::new(&view.root, shot.width, shot.height, native);
    let window = gtk::Window::builder()
        .application(app)
        .decorated(false)
        .child(&host)
        .build();
    if native {
        window.add_css_class("lc-offscreen");
        window.set_default_size(1, 1);
        window.set_can_target(false);
    } else {
        window.add_css_class("lc-window");
        window.set_default_size(shot.width, shot.height);
    }
    // Live data arrives asynchronously, but broadway paints a single frame: present only once
    // the controller has settled (or after 3 s).
    let started = Instant::now();
    let pending = Rc::new(Cell::new(Some((window, app.clone(), view, shot, failed))));
    glib::timeout_add_local(Duration::from_millis(50), move || {
        if !ctrl.is_settled() && started.elapsed() < Duration::from_secs(3) {
            return glib::ControlFlow::Continue;
        }
        if let Some((window, app, view, shot, failed)) = pending.take() {
            ctrl.freeze();
            present_and_capture(&window, &app, &view, shot, failed);
        }
        glib::ControlFlow::Break
    });
}

fn present_and_capture(
    window: &gtk::Window,
    app: &adw::Application,
    view: &MainView,
    shot: Screenshot,
    failed: Rc<Cell<bool>>,
) {
    window.present();

    // Capture once painting has gone quiet. Under broadway exactly one frame is painted (its frame
    // clock then waits for a browser that never connects), so the first frame must already be
    // complete; nothing here may queue another draw, as that would drop the painted render node.
    let paints = Rc::new(Cell::new(0u32));
    let last_paint = Rc::new(Cell::new(Instant::now()));
    if let Some(clock) = window.frame_clock() {
        let (paints, last_paint) = (paints.clone(), last_paint.clone());
        clock.connect_after_paint(move |_| {
            paints.set(paints.get() + 1);
            last_paint.set(Instant::now());
        });
    }
    let started = Instant::now();
    let app = app.clone();
    let content = view.root.clone();
    glib::timeout_add_local(Duration::from_millis(50), move || {
        let quiet = last_paint.get().elapsed() >= Duration::from_millis(300);
        if !(content.is_mapped() && paints.get() > 0 && quiet) {
            if started.elapsed() > Duration::from_secs(15) {
                eprintln!("legion-control: the page was never painted");
                failed.set(true);
                app.quit();
                return glib::ControlFlow::Break;
            }
            return glib::ControlFlow::Continue;
        }
        tracing::debug!(
            "capture after {} paint(s), {}x{}",
            paints.get(),
            content.width(),
            content.height()
        );
        match capture(&content, &shot) {
            Ok(()) => println!("{}", shot.out.display()),
            Err(e) => {
                eprintln!("legion-control: screenshot failed: {e}");
                failed.set(true);
            }
        }
        app.quit();
        glib::ControlFlow::Break
    });
}

fn capture(widget: &impl IsA<gtk::Widget>, shot: &Screenshot) -> anyhow::Result<()> {
    let (w, h) = (shot.width as f32, shot.height as f32);
    let paintable = gtk::WidgetPaintable::new(Some(widget));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, w as f64, h as f64);
    let node = snapshot
        .to_node()
        .ok_or_else(|| anyhow::anyhow!("nothing was drawn"))?;
    let renderer = gsk::CairoRenderer::new();
    renderer.realize_for_display(&widget.display())?;
    let texture = renderer.render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, w, h)));
    renderer.unrealize();
    if let Some(dir) = shot.out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    texture.save_to_png(&shot.out)?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------

mod imp {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[derive(Default)]
    pub struct Host {
        pub child: RefCell<Option<gtk::Widget>>,
        pub size: Cell<(i32, i32)>,
        /// Render the child (so it has a render node to capture) but draw nothing.
        pub invisible: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Host {
        const NAME: &'static str = "LcScreenshotHost";
        type Type = super::Host;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Host {
        fn dispose(&self) {
            if let Some(child) = self.child.take() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Host {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            // The window size is irrelevant; the child always gets the requested size.
            (0, 0, -1, -1)
        }

        fn size_allocate(&self, _width: i32, _height: i32, _baseline: i32) {
            if let Some(child) = self.child.borrow().as_ref() {
                let (w, h) = self.size.get();
                let _ = child.measure(gtk::Orientation::Horizontal, -1);
                let _ = child.measure(gtk::Orientation::Vertical, w);
                child.size_allocate(&gtk::Allocation::new(0, 0, w, h), -1);
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let Some(child) = self.child.borrow().clone() else {
                return;
            };
            if self.invisible.get() {
                let scratch = gtk::Snapshot::new();
                self.obj().snapshot_child(&child, &scratch);
                drop(scratch.to_node());
            } else {
                self.obj().snapshot_child(&child, snapshot);
            }
        }
    }
}

glib::wrapper! {
    pub struct Host(ObjectSubclass<imp::Host>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Host {
    fn new(child: &impl IsA<gtk::Widget>, width: i32, height: i32, invisible: bool) -> Self {
        let host: Self = glib::Object::new();
        host.imp().invisible.set(invisible);
        child.set_parent(&host);
        host.imp().child.replace(Some(child.clone().upcast()));
        host.imp().size.set((width, height));
        host
    }
}
