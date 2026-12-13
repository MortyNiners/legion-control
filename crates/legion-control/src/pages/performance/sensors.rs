//! Page-local readings the shared sampler does not take: the EC CPU temperature (the sensor the
//! firmware's fan thresholds refer to) and the firmware's full-speed flag, both from the hwmon
//! device of our kernel module (`temp1_input`, `fan_fullspeed`, world-readable).
//!
//! These attributes go through WMI and may block while the EC switches modes, so they are read
//! on the GIO thread pool when the page is shown and then every [`INTERVAL`] (or as chosen in
//! Settings › Sensor refresh, if that is longer). Results only land in a shared cell; the page
//! applies them from its controller listener, so a frozen controller (screenshot mode) also
//! freezes these values.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::{gio, glib, prelude::*};
use legion_control_core::read::{self, Sysfs};

use crate::data::{Controller, due};

const INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EcReadings {
    /// EC CPU temperature; `None` without the driver (the EC reports 0 for "no data").
    pub cpu_temp_c: Option<f64>,
    /// Firmware forces both fans to maximum speed.
    pub full_speed: Option<bool>,
}

pub type Shared = Rc<RefCell<EcReadings>>;

/// Fixed values for `--demo` (no I/O).
pub fn fixed(readings: EcReadings) -> Shared {
    Rc::new(RefCell::new(readings))
}

/// Starts sampling for as long as `page` exists; reads only while it is mapped.
pub fn watch(ctrl: &Controller, page: &impl IsA<gtk::Widget>) -> Shared {
    let reader = Rc::new(Reader {
        ctrl: ctrl.clone(),
        shared: Shared::default(),
        busy: Cell::new(false),
        last: Cell::new(None),
    });
    // First reading right away, so the values are there when the page is first shown.
    reader.request();
    let r = reader.clone();
    page.connect_map(move |_| r.request());
    let shared = reader.shared.clone();
    let weak = page.upcast_ref::<gtk::Widget>().downgrade();
    ctrl.subscribe(move |m| {
        let mapped = weak.upgrade().is_some_and(|page| page.is_mapped());
        if mapped && due(reader.last.get(), m.sensor_refresh.max(INTERVAL)) {
            reader.request();
        }
    });
    shared
}

struct Reader {
    ctrl: Controller,
    shared: Shared,
    busy: Cell<bool>,
    last: Cell<Option<Instant>>,
}

impl Reader {
    fn request(self: &Rc<Self>) {
        if self.busy.replace(true) {
            return;
        }
        self.last.set(Some(Instant::now()));
        let this = self.clone();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(read_ec).await;
            this.busy.set(false);
            if let Ok(readings) = result
                && this.shared.replace(readings) != readings
            {
                this.ctrl.notify();
            }
        });
    }
}

fn read_ec() -> EcReadings {
    let Some(dir) = Sysfs::from_env().find_hwmon() else {
        return EcReadings::default();
    };
    let cpu_temp_c = read::read_trimmed(&dir.join("temp1_input"))
        .and_then(|s| s.parse::<f64>().ok())
        .map(|milli| milli / 1000.0)
        .filter(|&c| c > 0.0);
    let full_speed =
        read::read_trimmed(&dir.join("fan_fullspeed")).and_then(|s| read::parse_bool(&s));
    EcReadings {
        cpu_temp_c,
        full_speed,
    }
}
