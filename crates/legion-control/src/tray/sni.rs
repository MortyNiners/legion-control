//! The StatusNotifierItem itself ([`ksni`], pure Rust, own D-Bus connection on the session
//! bus). Everything here runs on the `legion-tray` thread or ksni's executor thread and never
//! touches GTK: the menu is rebuilt from a [`TrayView`] the GTK side sends over a channel, and
//! clicks travel back as [`FromTray`] events.
//!
//! Every `update` makes ksni signal the changed properties to the shell, so the GTK side sends a
//! new view only when something visible changed and the sensor lines at most every few seconds.
//! Their newest values wait in [`LatestSensors`] and are put into the menu when it opens
//! (`AboutToShow`, which the GNOME extension and KDE call), so an open menu is never stale.
//!
//! Ubuntu's GNOME session shows SNI items through the AppIndicator extension (top bar menu);
//! KDE Plasma and most other desktops implement the watcher natively.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use futures_channel::mpsc::UnboundedSender;
use ksni::{
    Category, MenuItem, ToolTip,
    blocking::TrayMethods,
    menu::{RadioGroup, RadioItem, StandardItem},
};
use legion_control_core::{ThermalMode, ids};

use super::{
    icons, strings,
    view::{SensorLines, TrayView},
};
use crate::strings as app;

/// Newest sensor lines, written by the GTK thread on every model change without waking the tray.
pub type LatestSensors = Arc<Mutex<SensorLines>>;

/// GTK → tray thread.
pub enum ToTray {
    View(Box<TrayView>),
    Shutdown,
}

/// Tray → GTK main loop.
#[derive(Debug)]
pub enum FromTray {
    SetMode(ThermalMode),
    /// Show the window; carries the XDG activation token of the click when the host sent one,
    /// so the window may take focus on Wayland.
    Open(Option<String>),
    Quit,
    /// A StatusNotifierWatcher (tray host) is (not) there. The item re-registers by itself when
    /// the watcher comes back.
    Available(bool),
    /// The item could not be created at all (no session bus).
    Failed(String),
}

struct Item {
    view: TrayView,
    latest: LatestSensors,
    icon_name: String,
    pixmap: Vec<ksni::Icon>,
    overlays: [Vec<ksni::Icon>; 4],
    events: UnboundedSender<FromTray>,
    online: Arc<AtomicBool>,
}

impl Item {
    fn send(&self, event: FromTray) {
        // The receiver is gone only while the app quits.
        let _ = self.events.unbounded_send(event);
    }
}

/// The token is handed over by the host just before the click event; it may lag a moment.
fn activation_token() -> Option<String> {
    for _ in 0..3 {
        if let Some(token) = ksni::current_xdg_activation_token() {
            return Some(token);
        }
        thread::sleep(Duration::from_millis(2));
    }
    None
}

fn caption(label: &str) -> MenuItem<Item> {
    StandardItem {
        label: label.to_owned(),
        enabled: false,
        ..Default::default()
    }
    .into()
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        // Lets the host match the item to the desktop entry.
        ids::APP_ID.into()
    }

    fn title(&self) -> String {
        app::APP_NAME.into()
    }

    fn category(&self) -> Category {
        Category::Hardware
    }

    fn icon_name(&self) -> String {
        self.icon_name.clone()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.pixmap.clone()
    }

    fn overlay_icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.view
            .mode
            .and_then(|m| super::view::MODES.iter().position(|&x| x == m))
            .map(|i| self.overlays[i].clone())
            .unwrap_or_default()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: app::APP_NAME.into(),
            description: self.view.sensors.tooltip.clone(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(FromTray::Open(activation_token()));
    }

    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        self.send(FromTray::Open(activation_token()));
    }

    /// The menu opens: show the newest readings (ksni then signals what changed).
    fn menu_about_to_show(&mut self) {
        if let Ok(latest) = self.latest.lock()
            && self.view.sensors != *latest
        {
            self.view.sensors = latest.clone();
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let v = &self.view;
        vec![
            caption(&v.header),
            caption(app::THERMAL_MODE()),
            RadioGroup {
                selected: v.selected.unwrap_or(usize::MAX),
                select: Box::new(|item: &mut Self, i| {
                    if let Some(entry) = item.view.modes.get(i).filter(|e| e.enabled) {
                        item.send(FromTray::SetMode(entry.mode));
                    }
                }),
                options: v
                    .modes
                    .iter()
                    .enumerate()
                    .map(|(i, e)| RadioItem {
                        label: e.label.clone(),
                        enabled: e.enabled,
                        icon_data: v.dots[i].clone(),
                        ..Default::default()
                    })
                    .collect(),
            }
            .into(),
            // Always present (hidden when not needed) so the menu layout stays the same and
            // updates are sent as property changes.
            StandardItem {
                label: app::SETTINGS_READ_ONLY().into(),
                enabled: false,
                visible: v.read_only,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            caption(&v.sensors.temperatures),
            caption(&v.sensors.fans),
            caption(&v.gpu_mode),
            MenuItem::Separator,
            StandardItem {
                label: strings::open_app(),
                activate: Box::new(|item: &mut Self| {
                    item.send(FromTray::Open(activation_token()));
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: strings::QUIT().into(),
                activate: Box::new(|item: &mut Self| item.send(FromTray::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }

    fn watcher_online(&self) {
        self.online.store(true, Ordering::SeqCst);
        self.send(FromTray::Available(true));
    }

    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        tracing::info!("tray host offline: {reason:?}");
        self.online.store(false, Ordering::SeqCst);
        self.send(FromTray::Available(false));
        // Keep the item: it registers again when the watcher returns.
        true
    }
}

/// Picture of the panel icon: the installed symbolic icon by name, else a pixmap.
struct PanelIcon {
    name: String,
    pixmap: Vec<ksni::Icon>,
}

impl PanelIcon {
    /// Looks through the XDG data folders and may rasterise an SVG: runs on the tray thread,
    /// never on the GTK one (gdk-pixbuf decoding is thread-safe).
    fn resolve() -> Self {
        match icons::installed_icon_name() {
            Some(name) => Self {
                name,
                pixmap: Vec::new(),
            },
            None => {
                tracing::info!("app icon not installed, using the built-in copy");
                Self {
                    name: String::new(),
                    pixmap: icons::builtin_pixmap(),
                }
            }
        }
    }
}

/// Starts the `legion-tray` thread, which owns the item until [`ToTray::Shutdown`] or until the
/// sender is dropped.
pub fn spawn(
    view: TrayView,
    latest: LatestSensors,
    events: UnboundedSender<FromTray>,
) -> std::io::Result<mpsc::Sender<ToTray>> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("legion-tray".into())
        .spawn(move || run(view, latest, events, rx))?;
    Ok(tx)
}

fn run(
    view: TrayView,
    latest: LatestSensors,
    events: UnboundedSender<FromTray>,
    rx: mpsc::Receiver<ToTray>,
) {
    let icon = PanelIcon::resolve();
    let online = Arc::new(AtomicBool::new(true));
    let item = Item {
        view,
        latest,
        icon_name: icon.name,
        pixmap: icon.pixmap,
        overlays: icons::overlays(),
        events: events.clone(),
        online: online.clone(),
    };
    // Blocks this thread (not the GTK one) while it connects and registers. With
    // `assume_sni_available` a missing watcher is not fatal: the item waits for it, which
    // covers a session where the app autostarts before the shell extension is up.
    let handle = match item.assume_sni_available(true).spawn() {
        Ok(handle) => handle,
        Err(e) => {
            let _ = events.unbounded_send(FromTray::Failed(e.to_string()));
            return;
        }
    };
    let _ = events.unbounded_send(FromTray::Available(online.load(Ordering::SeqCst)));

    while let Ok(first) = rx.recv() {
        // Only the newest view matters; a shutdown wins over everything queued.
        let mut latest = None;
        for msg in std::iter::once(first).chain(rx.try_iter()) {
            match msg {
                ToTray::View(v) => latest = Some(v),
                ToTray::Shutdown => {
                    handle.shutdown().wait();
                    return;
                }
            }
        }
        if let Some(v) = latest
            && handle.update(|item| item.view = *v).is_none()
        {
            return;
        }
    }
    handle.shutdown().wait();
}
