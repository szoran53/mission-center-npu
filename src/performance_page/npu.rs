/* performance_page/npu.rs
 *
 * Copyright 2026 Mission Center Developers
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <http://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use std::cell::{Cell, RefCell};

use adw::{self, subclass::prelude::*};
use glib::{ParamSpec, Properties, Value};
use gtk::{gio, glib, prelude::*};

use magpie_types::npu::Npu;

use crate::{application::INTERVAL_STEP, settings, to_short_human_readable_time};

use crate::performance_page::widgets::{DatasetGroup, GraphWidget, ScalingSettings};

use super::{NpuDetails, PageExt};

const NPU_ACTIVE_THRESHOLD_HZ: f64 = 5.0;
const INTEL_UTIL_COMPUTING_THRESHOLD_PCT: f64 = 1.0;

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;

    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{} B", bytes)
    }
}

fn is_intel_vpu(npu: &Npu) -> bool {
    npu.info
        .as_ref()
        .and_then(|i| i.driver_name.as_deref())
        .map(|d| d == "intel_vpu")
        .unwrap_or(false)
        || npu
            .dynamic
            .as_ref()
            .and_then(|d| d.utilization_pct)
            .is_some()
}

mod imp {
    use super::*;

    #[derive(Properties)]
    #[properties(wrapper_type = super::PerformancePageNpu)]
    #[derive(gtk::CompositeTemplate)]
    #[template(resource = "/io/missioncenter/MissionCenter/ui/performance_page/npu.ui")]
    pub struct PerformancePageNpu {
        #[template_child]
        pub npu_id: TemplateChild<gtk::Label>,
        #[template_child]
        pub device_name: TemplateChild<gtk::Label>,
        #[template_child]
        pub graph_activity: TemplateChild<GraphWidget>,
        #[template_child]
        pub graph_max_duration: TemplateChild<gtk::Label>,
        #[template_child]
        pub context_menu: TemplateChild<gtk::Popover>,

        #[property(get = Self::name, set = Self::set_name, type = String)]
        name: RefCell<String>,
        #[property(get, set)]
        base_color: Cell<gtk::gdk::RGBA>,
        #[property(get, set)]
        summary_mode: Cell<bool>,
        #[property(get = Self::infobar_content, type = Option<gtk::Widget>)]
        pub infobar_content: NpuDetails,

        // ring buffer for windowed-peak Y scaling (AMD XDNA IRQ/s mode)
        peak_ring: RefCell<[f64; 60]>,
        peak_ring_pos: Cell<usize>,

        // static Intel NPU metadata cached for formatting dynamic rows
        is_intel: Cell<bool>,
        max_freq_mhz: Cell<u32>,
        sched_mode: RefCell<String>,
    }

    impl Default for PerformancePageNpu {
        fn default() -> Self {
            Self {
                npu_id: Default::default(),
                device_name: Default::default(),
                graph_activity: Default::default(),
                graph_max_duration: Default::default(),
                context_menu: Default::default(),

                name: RefCell::new(String::new()),
                base_color: Cell::new(gtk::gdk::RGBA::new(0.0, 0.0, 0.0, 1.0)),
                summary_mode: Cell::new(false),
                infobar_content: NpuDetails::new(),

                peak_ring: RefCell::new([0.0_f64; 60]),
                peak_ring_pos: Cell::new(0),

                is_intel: Cell::new(false),
                max_freq_mhz: Cell::new(0),
                sched_mode: RefCell::new(String::new()),
            }
        }
    }

    impl PerformancePageNpu {
        fn name(&self) -> String {
            self.name.borrow().clone()
        }

        fn set_name(&self, name: String) {
            if name == *self.name.borrow() {
                return;
            }
            self.name.replace(name);
        }

        fn infobar_content(&self) -> Option<gtk::Widget> {
            Some(self.infobar_content.clone().upcast())
        }
    }

    impl PerformancePageNpu {
        fn configure_context_menu(this: &super::PerformancePageNpu) {
            let right_click_controller = gtk::GestureClick::new();
            right_click_controller.set_button(3); // Secondary click (right click)
            right_click_controller.connect_released({
                let this = this.downgrade();
                move |_click, _n_press, x, y| {
                    let this = match this.upgrade() {
                        Some(this) => this,
                        None => return,
                    };
                    let this = this.imp();

                    this.context_menu
                        .set_pointing_to(Some(&gtk::gdk::Rectangle::new(
                            x.round() as i32,
                            y.round() as i32,
                            1,
                            1,
                        )));
                    this.context_menu.popup();
                }
            });
            this.add_controller(right_click_controller);
        }

        fn configure_actions(this: &super::PerformancePageNpu) {
            let actions = gio::SimpleActionGroup::new();
            this.insert_action_group("graph", Some(&actions));

            let action = gio::SimpleAction::new("copy", None);
            action.connect_activate({
                let this = this.downgrade();
                move |_, _| {
                    if let Some(this) = this.upgrade() {
                        let clipboard = this.clipboard();
                        clipboard.set_text(this.imp().data_summary().as_str());
                    }
                }
            });
            actions.add_action(&action);
        }

        fn data_summary(&self) -> String {
            if self.is_intel.get() {
                format!(
                    r#"{}

    {}

    Utilization:     {}
    Status:          {}
    Clock speed:     {}
    Memory used:     {}
    IRQ rate:        {}
    Driver:          {}
    Power / Sched:   {}
    PCI bus address: {}"#,
                    self.npu_id.label(),
                    self.device_name.label(),
                    self.infobar_content.activity().label(),
                    self.infobar_content.status_label().label(),
                    self.infobar_content.hwctx_count_label().label(),
                    self.infobar_content.context_count_label().label(),
                    self.infobar_content.partition_count_label().label(),
                    self.infobar_content.driver_version().label(),
                    self.infobar_content.xrt_version().label(),
                    self.infobar_content.pci_addr().label(),
                )
            } else {
                format!(
                    r#"{}

    {}

    Status:          {}
    HW Contexts:     {}
    Contexts:        {}
    Partitions:      {}"#,
                    self.npu_id.label(),
                    self.device_name.label(),
                    self.infobar_content.status_label().label(),
                    self.infobar_content.hwctx_count_label().label(),
                    self.infobar_content.context_count_label().label(),
                    self.infobar_content.partition_count_label().label(),
                )
            }
        }
    }

    impl PerformancePageNpu {
        pub fn set_static_information(
            this: &super::PerformancePageNpu,
            npu: &Npu,
        ) -> bool {
            let this = this.imp();

            this.npu_id.set_text("NPU");

            let intel = is_intel_vpu(npu);
            this.is_intel.set(intel);

            let device_id = npu
                .info
                .as_ref()
                .and_then(|i| i.device_id.clone())
                .unwrap_or_default();
            let device_name = npu
                .info
                .as_ref()
                .and_then(|i| i.device_name.clone())
                .unwrap_or_else(|| {
                    if intel {
                        "Intel NPU".to_string()
                    } else {
                        "Ryzen AI NPU".to_string()
                    }
                });
            this.device_name.set_text(&device_name);

            this.infobar_content.pci_addr().set_text(&device_id);

            let driver_version = npu
                .info
                .as_ref()
                .and_then(|i| i.driver_version.clone())
                .unwrap_or_default();
            this.infobar_content
                .driver_version()
                .set_text(&driver_version);

            if intel {
                let max_freq = npu
                    .info
                    .as_ref()
                    .and_then(|i| i.max_freq_mhz)
                    .unwrap_or(0);
                this.max_freq_mhz.set(max_freq);

                let sched = npu
                    .info
                    .as_ref()
                    .and_then(|i| i.sched_mode.clone())
                    .unwrap_or_default();
                this.sched_mode.replace(sched.clone());

                this.infobar_content
                    .activity_caption()
                    .set_text("Utilization");
                this.infobar_content
                    .hwctx_caption()
                    .set_text("Clock speed");
                this.infobar_content
                    .context_caption()
                    .set_text("Memory used");
                this.infobar_content
                    .partition_caption()
                    .set_text("IRQ rate");
                this.infobar_content
                    .xrt_caption()
                    .set_text("Power / Sched:");

                if !sched.is_empty() {
                    this.infobar_content.xrt_version().set_text(&sched);
                } else {
                    this.infobar_content.xrt_version().set_text("Unknown");
                }
            } else {
                let xrt_version = npu
                    .info
                    .as_ref()
                    .and_then(|i| i.xrt_version.clone())
                    .unwrap_or_default();
                this.infobar_content.xrt_version().set_text(&xrt_version);
            }

            true
        }

        pub fn update_readings(
            this: &super::PerformancePageNpu,
            npu: &Npu,
        ) -> bool {
            let this = this.imp();

            if this.is_intel.get() || is_intel_vpu(npu) {
                let util = npu
                    .dynamic
                    .as_ref()
                    .and_then(|d| d.utilization_pct)
                    .unwrap_or(0.0);
                let irq_rate = npu
                    .dynamic
                    .as_ref()
                    .and_then(|d| d.irq_rate_hz)
                    .unwrap_or(0.0);
                let cur_freq = npu
                    .dynamic
                    .as_ref()
                    .and_then(|d| d.current_freq_mhz)
                    .unwrap_or(0);
                let mem_bytes = npu
                    .dynamic
                    .as_ref()
                    .and_then(|d| d.memory_used_bytes)
                    .unwrap_or(0);
                let power_state = npu
                    .dynamic
                    .as_ref()
                    .and_then(|d| d.power_state.as_deref())
                    .unwrap_or("");

                let status = if util > INTEL_UTIL_COMPUTING_THRESHOLD_PCT
                    || irq_rate > NPU_ACTIVE_THRESHOLD_HZ
                {
                    "COMPUTING"
                } else if cur_freq > 0
                    || power_state.eq_ignore_ascii_case("D0")
                    || power_state.eq_ignore_ascii_case("active")
                {
                    "ACTIVE"
                } else {
                    "IDLE"
                };

                this.infobar_content.status_label().set_text(status);
                this.infobar_content
                    .status_label()
                    .remove_css_class("npu-computing");
                this.infobar_content
                    .status_label()
                    .remove_css_class("npu-loaded");
                match status {
                    "COMPUTING" => this
                        .infobar_content
                        .status_label()
                        .add_css_class("npu-computing"),
                    "ACTIVE" => this
                        .infobar_content
                        .status_label()
                        .add_css_class("npu-loaded"),
                    _ => {}
                }

                this.infobar_content
                    .activity()
                    .set_text(&format!("{:.1}%", util));

                let max_freq = this.max_freq_mhz.get();
                if max_freq > 0 {
                    this.infobar_content
                        .hwctx_count_label()
                        .set_text(&format!("{} / {} MHz", cur_freq, max_freq));
                } else {
                    this.infobar_content
                        .hwctx_count_label()
                        .set_text(&format!("{} MHz", cur_freq));
                }

                this.infobar_content
                    .context_count_label()
                    .set_text(&format_bytes(mem_bytes));

                this.infobar_content
                    .partition_count_label()
                    .set_text(&format!("{:.1} IRQ/s", irq_rate));

                let sched = this.sched_mode.borrow();
                let power_sched = match (power_state.is_empty(), sched.is_empty()) {
                    (false, false) => format!("{} ({})", power_state, sched.as_str()),
                    (false, true) => power_state.to_string(),
                    (true, false) => sched.clone(),
                    (true, true) => "Unknown".to_string(),
                };
                this.infobar_content.xrt_version().set_text(&power_sched);

                // Fixed 0..100% utilization graph
                this.graph_activity
                    .set_all_datasets_scaling(ScalingSettings::Fixed);
                this.graph_activity.set_dataset_max_scale(0, 100.0);
                this.graph_activity
                    .add_data_point(vec![vec![util as f32]]);

                return true;
            }

            let irq_rate = npu
                .dynamic
                .as_ref()
                .and_then(|d| d.irq_rate_hz)
                .unwrap_or(0.0);
            let hwctx_count = npu
                .dynamic
                .as_ref()
                .and_then(|d| d.hwctx_count)
                .unwrap_or(0);
            let context_count = npu
                .dynamic
                .as_ref()
                .and_then(|d| d.context_count)
                .unwrap_or(0);
            let partition_count = npu
                .dynamic
                .as_ref()
                .and_then(|d| d.partition_count)
                .unwrap_or(0);

            // Update status label
            let status = if irq_rate > NPU_ACTIVE_THRESHOLD_HZ {
                "COMPUTING"
            } else if hwctx_count > 0 {
                "LOADED"
            } else {
                "IDLE"
            };

            this.infobar_content.status_label().set_text(status);
            this.infobar_content
                .status_label()
                .remove_css_class("npu-computing");
            this.infobar_content
                .status_label()
                .remove_css_class("npu-loaded");
            match status {
                "COMPUTING" => this
                    .infobar_content
                    .status_label()
                    .add_css_class("npu-computing"),
                "LOADED" => this
                    .infobar_content
                    .status_label()
                    .add_css_class("npu-loaded"),
                _ => {}
            }

            // Update NpuDetails labels
            this.infobar_content
                .activity()
                .set_text(&format!("{:.1} IRQ/s", irq_rate));
            this.infobar_content
                .hwctx_count_label()
                .set_text(&format!("{}", hwctx_count));
            this.infobar_content
                .context_count_label()
                .set_text(&format!("{}", context_count));
            this.infobar_content
                .partition_count_label()
                .set_text(&format!("{}", partition_count));

            // Update activity graph with windowed-peak Y scaling
            this.update_activity_graph(irq_rate);

            true
        }

        pub(crate) fn update_animations(
            this: &super::PerformancePageNpu,
            new_ticks: f32,
        ) -> bool {
            this.imp().graph_activity.update_animation(new_ticks);
            true
        }

        fn update_activity_graph(&self, irq_rate: f64) {
            // Update peak ring buffer
            let pos = self.peak_ring_pos.get();
            {
                let mut ring = self.peak_ring.borrow_mut();
                ring[pos] = irq_rate;
            }
            self.peak_ring_pos.set((pos + 1) % 60);

            // Windowed peak with 10% headroom, minimum 10.0
            let peak = self
                .peak_ring
                .borrow()
                .iter()
                .cloned()
                .fold(0.0_f64, f64::max);
            let y_max = (peak * 1.1).max(10.0);

            self.graph_activity
                .set_all_datasets_scaling(ScalingSettings::Fixed);
            self.graph_activity.set_dataset_max_scale(0, y_max as f32);
            self.graph_activity
                .add_data_point(vec![vec![irq_rate as f32]]);
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PerformancePageNpu {
        const NAME: &'static str = "PerformancePageNpu";
        type Type = super::PerformancePageNpu;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for PerformancePageNpu {
        fn properties() -> &'static [ParamSpec] {
            Self::derived_properties()
        }

        fn set_property(&self, id: usize, value: &Value, pspec: &ParamSpec) {
            self.derived_set_property(id, value, pspec);
        }

        fn property(&self, id: usize, pspec: &ParamSpec) -> Value {
            self.derived_property(id, pspec)
        }

        fn constructed(&self) {
            self.parent_constructed();

            let settings = settings!();

            let activity = DatasetGroup::new();
            self.graph_activity.add_dataset(activity);
            self.graph_activity.connect_to_settings(&settings);

            let this = self.obj();
            Self::configure_actions(&this);
            Self::configure_context_menu(&this);
        }
    }

    impl WidgetImpl for PerformancePageNpu {}

    impl BoxImpl for PerformancePageNpu {}
}

glib::wrapper! {
    pub struct PerformancePageNpu(ObjectSubclass<imp::PerformancePageNpu>)
        @extends gtk::Box, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::ConstraintTarget, gtk::Accessible, gtk::Buildable;
}

impl PageExt for PerformancePageNpu {
    fn infobar_collapsed(&self) {
        self.imp().infobar_content.set_collapsed(true);
    }

    fn infobar_uncollapsed(&self) {
        self.imp().infobar_content.set_collapsed(false);
    }
}

impl PerformancePageNpu {
    pub fn new(name: &str) -> Self {
        fn update_refresh_rate_sensitive_labels(
            this: &PerformancePageNpu,
            settings: &gio::Settings,
        ) {
            let this = this.imp();

            let data_points = settings.int("performance-page-data-points") as u32;
            let delay = settings.uint64("app-update-interval-u64");

            let graph_max_duration =
                (((delay as f64) * INTERVAL_STEP) * (data_points as f64)).round() as u32;

            this.graph_max_duration
                .set_text(&to_short_human_readable_time(graph_max_duration));
        }

        let this: Self = glib::Object::builder().property("name", name).build();
        let settings = settings!();
        update_refresh_rate_sensitive_labels(&this, &settings);

        settings.connect_changed(Some("performance-page-data-points"), {
            let this = this.downgrade();
            move |settings, _| {
                if let Some(this) = this.upgrade() {
                    update_refresh_rate_sensitive_labels(&this, settings);
                }
            }
        });

        settings.connect_changed(Some("app-update-interval"), {
            let this = this.downgrade();
            move |settings, _| {
                if let Some(this) = this.upgrade() {
                    update_refresh_rate_sensitive_labels(&this, settings);
                }
            }
        });

        this
    }

    pub fn set_static_information(&self, npu: &Npu) -> bool {
        imp::PerformancePageNpu::set_static_information(self, npu)
    }

    pub fn update_readings(&self, npu: &Npu) -> bool {
        imp::PerformancePageNpu::update_readings(self, npu)
    }

    pub fn update_animations(&self, new_ticks: f32) -> bool {
        imp::PerformancePageNpu::update_animations(self, new_ticks)
    }
}
