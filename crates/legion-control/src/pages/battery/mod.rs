//! Battery & power page, with what the 82RG's firmware allows: the adapter is described by its
//! class, never in watts ([`UiModel::adapter`](crate::data::UiModel::adapter)), the battery
//! temperature is left out (not exposed; the voltage takes its place), "Also when on battery" is
//! left out (ideapad-laptop does not expose it) and "Power on
//! when the lid opens" says where BIOS setup has it instead of showing a switch.
//!
//! Only existing daemon setters change anything: the charging mode (the battery's
//! `charge_types`) and always-on USB charging (ideapad `usb_charging`). While the daemon is down,
//! the error banner ([`ServiceBanner`](crate::widgets::service_banner::ServiceBanner)) says so and
//! offers "Start service".
//!
//! Page-local strings live in [`strings`], the battery details read off the main loop (only
//! while the page is on screen) and the demo fixture in [`data`]; page CSS is
//! `resources/style/pages/battery.css`.

mod charging;
mod data;
mod options;
mod present;
mod status;
mod strings;

use std::{cell::RefCell, rc::Rc};

use gtk::prelude::*;

use super::{Navigate, PageId, page_box, page_link, scroller, title_block};
use crate::data::Controller;
use data::{DemoMode, Details, Inputs};
/// The message when GNOME's switch could not be turned off (`Controller::turn_off_charge_limit`).
pub use strings::CHARGE_LIMIT_OFF_FAILED;
/// What the page says about them, also for the tray's notification and the Dashboard.
pub use strings::{mode_title, rapid_charge_lock_line};

pub fn build(ctrl: &Controller, navigate: Navigate) -> (gtk::ScrolledWindow, gtk::Box) {
    let page = page_box();
    let banner = crate::widgets::service_banner::ServiceBanner::new(ctrl);
    page.append(&banner.root);
    page.append(&title_block(PageId::Battery));

    let demo = ctrl.with_model(|m| m.demo);
    let demo_mode = Rc::new(ctrl.with_model(DemoMode::new));

    let status = status::BatteryPanel::new();
    page.append(&status.root);
    let charging = charging::ChargingPanel::new(ctrl, demo_mode.clone());
    page.append(&charging.root);
    let options = options::OptionsPanel::new(ctrl, navigate);
    page.append(&options.root);

    // Capacities and voltage: the demo fixture, or read live on a worker thread (once now,
    // then only while the page is mapped).
    let details: Rc<RefCell<Option<Details>>> =
        Rc::new(RefCell::new(demo.then(data::demo_details)));
    if !demo {
        data::watch(ctrl, &page, Rc::downgrade(&details));
    }

    ctrl.subscribe(move |m| {
        let details = details.borrow();
        let mode = demo_mode.resolve(m);
        let inputs = if m.demo {
            Inputs::demo(m, mode)
        } else {
            Inputs::live(m, details.as_ref(), m.battery_mode_now())
        };
        banner.update(m);
        status.update(&present::present(&inputs), inputs.percent);
        charging.update(m, mode);
        options.update(m, details.as_ref());
    });

    (scroller(&page), page)
}
