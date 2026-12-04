//! The Performance tab of a host or VM (`PerformancePage`): the original's
//! default graphs (CPU, memory, network and, for VMs, disks) drawn with
//! `egui_plot` from the archives the backend keeps up to date
//! ([`xen_core::performance`]), the Zoom ranges (10 minutes to a year;
//! the archive used follows the range, as in the original), and the VM
//! lifecycle events as markers.
//!
//! Like consoles, a performance feed is opened when its tab is shown and
//! closed (its handle dropped) when the object is no longer selected.

use std::collections::HashMap;

use egui::{Color32, RichText, Ui};
use egui_plot::{GridMark, Line, Plot, PlotPoints, VLine};
use xapi::DataSourceRecord;
use xen_core::alerts;
use xen_core::format::{clock_utc, day_utc, memory_size};
use xen_core::performance::{self, GraphDef, GraphKind, PerfHandle, PerfStatus, PerfTarget, Unit};
use xen_core::{BackendHandle, Command, ConnectionId, ConnectionModel, ConnectionView};
use xen_rrd::Archives;

use crate::i18n::fill;
use crate::perf_chart::{self, CpuView, LegendItem, LegendState, Series, Swatch};
use crate::perf_strings::perf_strings;

/// Which performance feed: connection and object.
pub type PerfKey = (ConnectionId, PerfTarget);

/// The Zoom menu's ranges (`PerformancePage`), plus 2 hours: the span of
/// the minute archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zoom {
    TenMinutes,
    Hour,
    TwoHours,
    Day,
    Week,
    Month,
    Year,
}

impl Zoom {
    pub const ALL: [Self; 7] = [
        Self::TenMinutes,
        Self::Hour,
        Self::TwoHours,
        Self::Day,
        Self::Week,
        Self::Month,
        Self::Year,
    ];

    /// Width in seconds; one second less than the nominal range, as the
    /// original's `ZoomToRange` (so 10 minutes still uses the 5 s archive).
    pub fn seconds(self) -> i64 {
        let nominal = match self {
            Self::TenMinutes => 600,
            Self::Hour => 3600,
            Self::TwoHours => 7200,
            Self::Day => 86_400,
            Self::Week => 7 * 86_400,
            Self::Month => 30 * 86_400,
            Self::Year => 366 * 86_400,
        };
        nominal - 1
    }

    pub fn label(self) -> &'static str {
        let p = perf_strings();
        match self {
            Self::TenMinutes => p.zoom_10_minutes,
            Self::Hour => p.zoom_hour,
            Self::TwoHours => p.zoom_2_hours,
            Self::Day => p.zoom_day,
            Self::Week => p.zoom_week,
            Self::Month => p.zoom_month,
            Self::Year => p.zoom_year,
        }
    }
}

/// What the tab asks the window for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PerfAction {
    /// Open the alert settings of the shown object.
    EditAlerts,
}

/// Open performance feeds, the zoom and how a CPU graph shows its CPUs.
pub struct Performance {
    open: HashMap<PerfKey, PerfHandle>,
    pub zoom: Zoom,
    pub cpu_view: CpuView,
}

impl Default for Performance {
    fn default() -> Self {
        Self {
            open: HashMap::new(),
            zoom: Zoom::TenMinutes,
            cpu_view: CpuView::default(),
        }
    }
}

/// The least height of a graph's plot (`GraphList.GRAPH_HEIGHT`); the
/// cards share the tab's height above it.
const GRAPH_HEIGHT: f32 = 150.0;
/// What a card takes besides its plot: its margins, its title row, a row or
/// two of key and the space under it.
const CARD_CHROME: f32 = 96.0;
/// The summary tiles' row.
const SUMMARY_HEIGHT: f32 = 84.0;
/// The width from which the cards go in two columns.
const TWO_COLUMNS: f32 = 900.0;
/// Between cards and tiles.
const CARD_GAP: f32 = 10.0;

impl Performance {
    /// Closes the feeds that are not shown any more.
    pub fn retain(&mut self, shown: Option<&PerfKey>, alive: impl Fn(ConnectionId) -> bool) {
        self.open.retain(|k, _| Some(k) == shown && alive(k.0));
    }

    /// The feed of `key` (opened on first use).
    pub fn handle(&mut self, backend: &BackendHandle, key: &PerfKey) -> &PerfHandle {
        self.open.entry(key.clone()).or_insert_with(|| {
            let (handle, link) = performance::pair();
            backend.send(Command::OpenPerformance {
                connection: key.0,
                target: key.1.clone(),
                link,
            });
            handle
        })
    }

    /// Whether a feed is open for `key`.
    #[cfg(test)]
    pub fn is_open(&self, key: &PerfKey) -> bool {
        self.open.contains_key(key)
    }

    /// Draws the tab.
    pub fn tab(
        &mut self,
        ui: &mut Ui,
        backend: &BackendHandle,
        conn: &ConnectionView,
        key: &PerfKey,
    ) -> Option<PerfAction> {
        let p = perf_strings();
        let data = self.handle(backend, key).data();
        let mut action = None;
        // The period on the left, as a pull-down of the original's zoom
        // levels; the alert settings on the right.
        ui.horizontal(|ui| {
            let zoom = crate::controls::pull_down_button(
                ui,
                fill(p.showing, &[("range", self.zoom.label())]),
            )
            .on_hover_text(p.zoom);
            crate::controls::menu_popup(&zoom).show(|ui| {
                for zoom in Zoom::ALL {
                    if ui
                        .selectable_label(self.zoom == zoom, zoom.label())
                        .clicked()
                    {
                        self.zoom = zoom;
                        ui.close();
                    }
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(p.alert_settings).clicked() {
                    action = Some(PerfAction::EditAlerts);
                }
            });
        });
        ui.add_space(4.0);
        match &data.status {
            PerfStatus::Loading => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(p.graph_loading);
                });
            }
            PerfStatus::NotRunning => {
                ui.label(RichText::new(p.perf_not_running).weak());
            }
            PerfStatus::Disconnected => {
                ui.label(RichText::new(p.perf_disconnected).weak());
            }
            PerfStatus::Failed(e) => {
                ui.colored_label(
                    crate::theme::tone(ui, crate::theme::Tone::Error),
                    fill(p.perf_failed, &[("error", e)]),
                );
            }
            PerfStatus::Gone => {
                ui.label(p.perf_gone);
                return action;
            }
            PerfStatus::Live => {}
        }
        ui.separator();
        let model = &conn.model;
        let graphs = performance::default_graphs(model, &key.1);
        // The right edge: the newest point the server sent (its clock),
        // or now.
        let to = latest(&data.archives).unwrap_or_else(now);
        let from = to - self.zoom.seconds();
        let uuid = target_uuid(model, &key.1).unwrap_or_default();
        let events: Vec<(i64, String)> = alerts::graph_events(model, &uuid)
            .into_iter()
            .filter(|(t, _)| *t >= from && *t <= to)
            .collect();
        let graphs: Vec<GraphData> = graphs
            .iter()
            .map(|g| graph_data(ui, model, key, &data, g, from, to))
            .collect();
        // Two columns of cards when they are wide enough; the cards share
        // the tab's height, none lower than GRAPH_HEIGHT.
        let columns = if ui.available_width() >= TWO_COLUMNS {
            2
        } else {
            1
        };
        let rows = graphs.len().div_ceil(columns).max(1);
        let height = ((ui.available_height() - SUMMARY_HEIGHT - 8.0) / rows as f32 - CARD_CHROME)
            .max(GRAPH_HEIGHT);
        egui::ScrollArea::vertical()
            .id_salt("perf-scroll")
            .auto_shrink(false)
            .show(ui, |ui| {
                summary(ui, &graphs);
                ui.add_space(CARD_GAP);
                for (r, row) in graphs.chunks(columns).enumerate() {
                    ui.columns(columns, |cells| {
                        for (c, (cell, graph)) in cells.iter_mut().zip(row).enumerate() {
                            graph_card(
                                cell,
                                key,
                                data.status == PerfStatus::Loading,
                                graph,
                                r * columns + c,
                                from,
                                to,
                                &events,
                                &mut self.cpu_view,
                                height,
                            );
                        }
                    });
                    ui.add_space(CARD_GAP);
                }
                if !events.is_empty() {
                    ui.label(RichText::new(p.events_label).strong());
                    for (t, name) in events.iter().rev() {
                        ui.label(format!(
                            "{}  {}",
                            xen_core::format::datetime_utc(*t, true),
                            crate::alerts_view::message_title(name)
                        ));
                    }
                }
            });
        if data.status == PerfStatus::Live || data.status == PerfStatus::Loading {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs(1));
        }
        action
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn latest(archives: &Archives) -> Option<i64> {
    xen_rrd::Interval::ALL
        .into_iter()
        .filter_map(|i| archives.last_time(i))
        .max()
}

fn target_uuid(model: &ConnectionModel, target: &PerfTarget) -> Option<String> {
    match target {
        PerfTarget::Host(h) => model.hosts.get(h).map(|r| r.uuid.clone()),
        PerfTarget::Vm(v) => model.vms.get(v).map(|r| r.uuid.clone()),
    }
}

/// The title of a default graph.
pub fn graph_title(kind: GraphKind) -> &'static str {
    let p = perf_strings();
    match kind {
        GraphKind::Cpu => p.graph_cpu,
        GraphKind::Memory => p.graph_memory,
        GraphKind::Network => p.graph_network,
        GraphKind::Disk => p.graph_disk,
    }
}

/// The friendly name of a data source (`Helpers.GetFriendlyDataSourceName`
/// for the default graphs' sources).
pub fn source_name(model: &ConnectionModel, target: &PerfTarget, name: &str) -> String {
    let p = perf_strings();
    let num = |rest: &str| rest.chars().all(|c| c.is_ascii_digit()) && !rest.is_empty();
    if let Some(n) = name.strip_prefix("cpu").filter(|r| num(r)) {
        return fill(p.ds_cpu, &[("0", n)]);
    }
    match name {
        "cpu_avg" => return p.ds_cpu_avg.to_owned(),
        "cpu_usage" => return p.ds_cpu_usage.to_owned(),
        "memory_free_kib" | "memory_internal_free" => return p.ds_used_memory.to_owned(),
        "memory_total_kib" | "memory" => return p.ds_total_memory.to_owned(),
        "loadavg" => return p.ds_loadavg.to_owned(),
        _ => {}
    }
    let split = |prefix: &str| -> Option<(String, bool)> {
        let rest = name.strip_prefix(prefix)?;
        if let Some(d) = rest.strip_suffix("_rx") {
            Some((d.to_owned(), true))
        } else {
            rest.strip_suffix("_tx").map(|d| (d.to_owned(), false))
        }
    };
    if let Some((device, rx)) = split("pif_") {
        let n = device.strip_prefix("eth").unwrap_or(&device).to_owned();
        return fill(if rx { p.ds_nic_rx } else { p.ds_nic_tx }, &[("0", &n)]);
    }
    if let Some((device, rx)) = split("vif_") {
        // `{network} Receive`, as the original names a VIF by its network.
        let network = match target {
            PerfTarget::Vm(v) => model.vms.get(v).and_then(|vm| {
                vm.vifs
                    .iter()
                    .filter_map(|r| model.get(r))
                    .find(|vif| vif.device == device)
                    .and_then(|vif| model.get(&vif.network))
                    .map(|n| n.name_label.clone())
            }),
            PerfTarget::Host(_) => None,
        };
        let label = network.unwrap_or_else(|| fill(p.ds_vif_default, &[("device", &device)]));
        return fill(if rx { p.ds_vif_rx } else { p.ds_vif_tx }, &[("0", &label)]);
    }
    if let Some(rest) = name.strip_prefix("vbd_") {
        let (device, read) = match (rest.strip_suffix("_read"), rest.strip_suffix("_write")) {
            (Some(d), _) => (d, true),
            (_, Some(d)) => (d, false),
            _ => return name.to_owned(),
        };
        // `Disk {userdevice}`, as the original.
        let user = match target {
            PerfTarget::Vm(v) => model.vms.get(v).and_then(|vm| {
                vm.vbds
                    .iter()
                    .filter_map(|r| model.get(r))
                    .find(|vbd| vbd.device == device)
                    .map(|vbd| vbd.userdevice.clone())
            }),
            PerfTarget::Host(_) => None,
        };
        let label = user.unwrap_or_else(|| device.to_owned());
        return fill(
            if read { p.ds_vbd_read } else { p.ds_vbd_write },
            &[("0", &label)],
        );
    }
    name.to_owned()
}

/// A value with its unit, as the axis and the hover label show it.
pub fn value_text(unit: Unit, v: f64) -> String {
    match unit {
        Unit::Percent => format!("{v:.0}%"),
        Unit::Bytes => memory_size(v.max(0.0) as i64, true),
        Unit::BytesPerSecond => format!("{}/s", rate(v)),
        Unit::Plain => {
            if v.abs() >= 100.0 {
                format!("{v:.0}")
            } else {
                format!("{v:.2}")
            }
        }
    }
}

fn rate(v: f64) -> String {
    let v = v.max(0.0);
    if v >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} GB", v / (1024.0 * 1024.0 * 1024.0))
    } else if v >= 1024.0 * 1024.0 {
        format!("{:.1} MB", v / (1024.0 * 1024.0))
    } else if v >= 1024.0 {
        format!("{:.0} kB", v / 1024.0)
    } else {
        format!("{v:.0} B")
    }
}

/// The unit a graph's axis uses (its first drawn source's).
fn graph_unit(graph: &GraphDef, sources: &[DataSourceRecord]) -> Unit {
    graph
        .sources
        .iter()
        .find(|s| performance::is_drawn(s))
        .map(|s| performance::unit_of(s, sources).0)
        .unwrap_or(Unit::Plain)
}

/// What a graph shows over the window: its lines, the data source each
/// comes from, and what its card and the summary say about it.
struct GraphData {
    kind: GraphKind,
    unit: Unit,
    lines: Vec<Series>,
    /// The data source of each line, in the same order.
    sources: Vec<String>,
    max_y: f64,
    /// The memory graph's whole memory (its scale), newest.
    total: Option<f64>,
    /// A VM without its guest agent reports no free memory.
    needs_tools: bool,
}

fn graph_data(
    ui: &Ui,
    model: &ConnectionModel,
    key: &PerfKey,
    data: &xen_core::PerfData,
    graph: &GraphDef,
    from: i64,
    to: i64,
) -> GraphData {
    let unit = graph_unit(graph, &data.sources);
    let needs_tools = graph.kind == GraphKind::Memory
        && matches!(key.1, PerfTarget::Vm(_))
        && data.status != PerfStatus::Loading
        && data
            .archives
            .series(xen_rrd::Interval::FiveSeconds, "memory_internal_free")
            .is_empty()
        && data
            .archives
            .series(xen_rrd::Interval::OneDay, "memory_internal_free")
            .is_empty();
    let mut lines: Vec<Series> = Vec::new();
    let mut sources = Vec::new();
    let mut max_y: f64 = 0.0;
    for (i, source) in graph
        .sources
        .iter()
        .filter(|s| performance::is_drawn(s))
        .enumerate()
    {
        let points = performance::plot_points(&data.archives, &data.sources, source, from, to);
        let mut segments: Vec<Vec<[f64; 2]>> = vec![Vec::new()];
        for (t, v) in points {
            if v.is_finite() && v >= 0.0 {
                max_y = max_y.max(v);
                segments.last_mut().expect("a segment").push([t as f64, v]);
            } else if !segments.last().is_some_and(Vec::is_empty) {
                segments.push(Vec::new());
            }
        }
        segments.retain(|s| !s.is_empty());
        lines.push((
            source_name(model, &key.1, source),
            crate::theme::series(ui.visuals(), i),
            segments,
        ));
        sources.push(source.clone());
    }
    // The memory graph spans the whole memory, as the original's
    // (`DataSet.GetMemoryMax`): the newest total.
    let total = match graph.kind {
        GraphKind::Memory => graph
            .sources
            .iter()
            .find(|s| !performance::is_drawn(s))
            .and_then(|s| {
                let (_, factor) = performance::unit_of(s, &data.sources);
                data.archives
                    .points(s, from, to)
                    .iter()
                    .rev()
                    .find(|p| p.1.is_finite())
                    .map(|p| p.1 * factor)
            }),
        _ => None,
    };
    GraphData {
        kind: graph.kind,
        unit,
        lines,
        sources,
        max_y,
        total,
        needs_tools,
    }
}

impl GraphData {
    fn many_cpus(&self) -> bool {
        self.kind == GraphKind::Cpu && self.lines.len() > 1
    }

    /// The sum of the newest values of the lines whose source `keep`s.
    fn newest_sum(&self, keep: impl Fn(&str) -> bool) -> Option<f64> {
        let values: Vec<f64> = self
            .lines
            .iter()
            .zip(&self.sources)
            .filter(|(_, s)| keep(s))
            .filter_map(|(l, _)| perf_chart::newest(l))
            .collect();
        (!values.is_empty()).then(|| values.iter().sum())
    }

    /// The headline of the graph's card and tile: the CPUs' average use,
    /// the memory used, the network's or the disks' total rate.
    fn headline(&self) -> Option<f64> {
        if self.many_cpus() {
            perf_chart::aggregate(&self.lines)
                .newest()
                .map(|(_, mean, _)| mean)
        } else {
            self.newest_sum(|_| true)
        }
    }

    fn headline_text(&self) -> String {
        self.headline()
            .map(|v| value_text(self.unit, v))
            .unwrap_or_else(|| "—".to_owned())
    }
}

/// The summary over the cards: a tile per graph with its headline, the CPU
/// average's line over the window, the share of the memory used, the
/// rates sent and received, read and written.
fn summary(ui: &mut Ui, graphs: &[GraphData]) {
    let p = perf_strings();
    if graphs.is_empty() {
        return;
    }
    ui.columns(graphs.len(), |cells| {
        for (cell, g) in cells.iter_mut().zip(graphs) {
            card_frame(cell).show(cell, |ui| {
                ui.set_width(ui.available_width());
                // The tiles of the row end together (the CPU's has a line).
                ui.set_min_height(SUMMARY_HEIGHT - 12.0);
                ui.label(RichText::new(tile_title(g.kind)).small().weak());
                let value = if g.needs_tools {
                    "—".to_owned()
                } else {
                    g.headline_text()
                };
                ui.label(RichText::new(value).size(20.0).strong());
                let rate = |v: Option<f64>| v.map(|v| value_text(g.unit, v)).unwrap_or_default();
                let detail = match g.kind {
                    GraphKind::Cpu => {
                        sparkline(ui, g);
                        return;
                    }
                    GraphKind::Memory if g.needs_tools => p.graph_needs_tools_short.to_owned(),
                    GraphKind::Memory => match (g.headline(), g.total) {
                        (Some(used), Some(total)) if total > 0.0 => fill(
                            p.tile_memory_of,
                            &[
                                ("total", &value_text(g.unit, total)),
                                ("percent", &format!("{:.0}", 100.0 * used / total)),
                            ],
                        ),
                        _ => String::new(),
                    },
                    GraphKind::Network => fill(
                        p.tile_network_rates,
                        &[
                            ("sent", &rate(g.newest_sum(|s| s.ends_with("_tx")))),
                            ("received", &rate(g.newest_sum(|s| s.ends_with("_rx")))),
                        ],
                    ),
                    GraphKind::Disk => fill(
                        p.tile_disk_rates,
                        &[
                            ("read", &rate(g.newest_sum(|s| s.ends_with("_read")))),
                            ("written", &rate(g.newest_sum(|s| s.ends_with("_write")))),
                        ],
                    ),
                };
                ui.label(RichText::new(detail).small().weak());
            });
        }
    });
}

/// A tile's name for a graph.
fn tile_title(kind: GraphKind) -> &'static str {
    let p = perf_strings();
    match kind {
        GraphKind::Cpu => p.tile_cpu,
        GraphKind::Memory => p.tile_memory,
        GraphKind::Network => p.tile_network,
        GraphKind::Disk => p.tile_disk,
    }
}

/// The CPU tile's line: the average over the window.
fn sparkline(ui: &mut Ui, g: &GraphData) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 20.0), egui::Sense::hover());
    let points: Vec<[f64; 2]> = if g.many_cpus() {
        perf_chart::aggregate(&g.lines)
            .segments
            .iter()
            .flat_map(|s| s.times.iter().zip(&s.mean).map(|(t, v)| [*t, *v]))
            .collect()
    } else {
        g.lines
            .iter()
            .flat_map(|l| l.2.iter().flatten().copied())
            .collect()
    };
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return;
    };
    let span = (last[0] - first[0]).max(1.0);
    let top = if g.unit == Unit::Percent {
        100.0
    } else {
        g.max_y.max(1e-9)
    };
    let color = crate::theme::series(ui.visuals(), 0);
    let line: Vec<egui::Pos2> = points
        .iter()
        .map(|p| {
            egui::pos2(
                rect.left() + ((p[0] - first[0]) / span) as f32 * rect.width(),
                rect.bottom() - (p[1] / top).clamp(0.0, 1.0) as f32 * rect.height(),
            )
        })
        .collect();
    // The area under the line, as thin columns (the outline is not convex).
    for pair in line.windows(2) {
        ui.painter().add(egui::Shape::convex_polygon(
            vec![
                pair[0],
                pair[1],
                egui::pos2(pair[1].x, rect.bottom()),
                egui::pos2(pair[0].x, rect.bottom()),
            ],
            color.gamma_multiply(0.18),
            egui::Stroke::NONE,
        ));
    }
    ui.painter()
        .add(egui::Shape::line(line, egui::Stroke::new(1.4, color)));
}

/// A card: the panel's colour a step lighter (white in the light theme),
/// a hairline and round corners, as the summary tiles and the graphs sit in.
fn card_frame(ui: &Ui) -> egui::Frame {
    let visuals = ui.visuals();
    let fill = if visuals.dark_mode {
        visuals.panel_fill.lerp_to_gamma(Color32::WHITE, 0.04)
    } else {
        Color32::WHITE
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(visuals.widgets.noninteractive.bg_stroke)
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(16, 14))
}

/// A graph's card: its title and headline, for several CPUs the switch of
/// their views, the graph and its key under it.
#[allow(clippy::too_many_arguments)]
fn graph_card(
    ui: &mut Ui,
    key: &PerfKey,
    loading: bool,
    g: &GraphData,
    index: usize,
    from: i64,
    to: i64,
    events: &[(i64, String)],
    cpu_view: &mut CpuView,
    height: f32,
) {
    let p = perf_strings();
    card_frame(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        // The cards of a row end together (a key may take two rows).
        ui.set_min_height(height + CARD_CHROME - 20.0);
        let views = |ui: &mut Ui, cpu_view: &mut CpuView| {
            crate::controls::segmented(
                ui,
                cpu_view,
                [
                    (CpuView::Average, p.cpu_view_average),
                    (CpuView::PerCpu, p.cpu_view_per_cpu),
                    (CpuView::HeatMap, p.cpu_view_heat_map),
                ],
            );
        };
        // The views' switch at the title row's right end, or under the
        // title in a narrow card (on one row they would run into each
        // other).
        let switch_beside = g.many_cpus() && ui.available_width() >= 480.0;
        ui.horizontal(|ui| {
            ui.label(RichText::new(graph_title(g.kind)).strong());
            if !g.needs_tools {
                ui.label(RichText::new(g.headline_text()).weak());
            }
            if switch_beside {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    views(ui, cpu_view);
                });
            }
        });
        if g.many_cpus() && !switch_beside {
            views(ui, cpu_view);
        }
        if g.needs_tools {
            ui.label(RichText::new(p.graph_needs_tools).weak());
            return;
        }
        let unit = g.unit;
        let id = format!("perf-graph-{}-{index}", key.0);
        if g.many_cpus() && *cpu_view == CpuView::PerCpu {
            perf_chart::per_cpu_grid(ui, &g.lines, from as f64, to as f64, 100.0, |v| {
                value_text(unit, v)
            });
        } else if g.many_cpus() && *cpu_view == CpuView::HeatMap {
            heat_map(ui, &id, &g.lines, from, to, height);
        } else {
            let mut plot = base_plot(&id, from, to, unit, height);
            plot = match (unit, g.total) {
                (Unit::Percent, _) => plot.include_y(100.0),
                (_, Some(total)) => plot.include_y(total.max(g.max_y)),
                _ => plot.include_y(g.max_y * 1.05).include_y(1.0),
            };
            let legend_id = ui.make_persistent_id(("perf-legend", &id));
            let state = LegendState::load(ui, legend_id);
            let event_color = crate::theme::muted(ui.visuals());
            let vlines = |plot_ui: &mut egui_plot::PlotUi<'_>| {
                for (t, name) in events {
                    plot_ui.vline(
                        VLine::new(crate::alerts_view::message_title(name), *t as f64)
                            .color(event_color)
                            .width(1.0),
                    );
                }
            };
            let items = if g.many_cpus() {
                average_graph(ui, plot, &g.lines, &state, unit, vlines)
            } else {
                // A filled area under each line, while there are few.
                let filled = g.lines.len() <= 2;
                let items = g
                    .lines
                    .iter()
                    .map(|l| LegendItem {
                        key: l.0.clone(),
                        name: l.0.clone(),
                        color: l.1,
                        swatch: Swatch::Line,
                        value: perf_chart::newest(l)
                            .map(|v| value_text(unit, v))
                            .unwrap_or_default(),
                    })
                    .collect();
                plot.show(ui, |plot_ui| {
                    for (name, color, segments) in &g.lines {
                        if !state.shown(name) {
                            continue;
                        }
                        let (color, width) = state.style(name, *color, 1.8);
                        for segment in segments {
                            let mut line =
                                Line::new(name.clone(), PlotPoints::new(segment.clone()))
                                    .color(color)
                                    .width(width);
                            if filled {
                                line = line.fill(0.0).fill_alpha(0.16);
                            }
                            plot_ui.line(line);
                        }
                    }
                    vlines(plot_ui);
                });
                items
            };
            perf_chart::legend(ui, legend_id, &items);
        }
        if g.lines.iter().all(|l| l.2.is_empty()) && !loading {
            ui.label(RichText::new(p.graph_no_data).weak());
        }
    });
}

/// A graph's plot with the window's axes: times along `from`..`to`,
/// values in `unit`, `height` tall and not moved by the pointer.
fn base_plot<'a>(id: &str, from: i64, to: i64, unit: Unit, height: f32) -> Plot<'a> {
    let span = to - from;
    Plot::new(id)
        .height(height)
        .show_background(false)
        .show_grid([false, true])
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .include_x(from as f64)
        .include_x(to as f64)
        .include_y(0.0)
        .x_grid_spacer(time_grid)
        .x_axis_formatter(move |mark: GridMark, _| axis_time(mark.value as i64, span))
        .y_axis_formatter(move |mark: GridMark, _| value_text(unit, mark.value))
        .label_formatter(move |hover| match hover {
            egui_plot::HoverPosition::NearDataPoint {
                plot_name,
                position,
                ..
            } => Some(format!(
                "{plot_name}\n{}\n{}",
                xen_core::format::datetime_utc(position.x as i64, true),
                value_text(unit, position.y)
            )),
            egui_plot::HoverPosition::Elsewhere { .. } => None,
        })
}

/// Several CPUs as their average, the band from the least to the most used
/// CPU at each moment, and the busiest CPU of the period, dashed; returns
/// the key's entries.
fn average_graph<'a>(
    ui: &mut Ui,
    plot: Plot<'a>,
    lines: &[Series],
    state: &LegendState,
    unit: Unit,
    vlines: impl FnOnce(&mut egui_plot::PlotUi<'a>) + 'a,
) -> Vec<LegendItem> {
    let p = perf_strings();
    let aggregate = perf_chart::aggregate(lines);
    let average = crate::theme::series(ui.visuals(), 0);
    let busy = crate::theme::series(ui.visuals(), 1);
    let busiest = aggregate.busiest.map(|i| lines[i].clone());
    let newest = aggregate.newest();
    let mut items = vec![
        LegendItem {
            key: "average".into(),
            name: p.legend_average.into(),
            color: average,
            swatch: Swatch::Line,
            value: newest
                .map(|(_, mean, _)| value_text(unit, mean))
                .unwrap_or_default(),
        },
        LegendItem {
            key: "range".into(),
            name: p.legend_range.into(),
            color: average,
            swatch: Swatch::Band,
            value: newest
                .map(|(min, _, max)| {
                    format!("{} – {}", value_text(unit, min), value_text(unit, max))
                })
                .unwrap_or_default(),
        },
    ];
    if let Some(b) = &busiest {
        items.push(LegendItem {
            key: "busiest".into(),
            name: fill(p.legend_busiest, &[("cpu", &b.0)]),
            color: busy,
            swatch: Swatch::Line,
            value: perf_chart::newest(b)
                .map(|v| value_text(unit, v))
                .unwrap_or_default(),
        });
    }
    let (range_color, _) = state.style("range", average, 1.0);
    let (average_color, average_width) = state.style("average", average, 2.0);
    let (busy_color, busy_width) = state.style("busiest", busy, 1.0);
    let (show_range, show_average, show_busiest) = (
        state.shown("range"),
        state.shown("average"),
        state.shown("busiest"),
    );
    let (range_name, average_name) = (p.legend_range, p.legend_average);
    plot.show(ui, move |plot_ui| {
        for s in &aggregate.segments {
            if show_range {
                plot_ui.add(
                    egui_plot::FilledArea::new(range_name, &s.times, &s.min, &s.max)
                        .fill_color(range_color.gamma_multiply(0.22))
                        .allow_hover(false),
                );
            }
        }
        if show_busiest && let Some((name, _, segments)) = busiest {
            for segment in segments {
                plot_ui.line(
                    Line::new(name.clone(), PlotPoints::new(segment))
                        .color(busy_color)
                        .width(busy_width)
                        .style(egui_plot::LineStyle::Dashed { length: 6.0 }),
                );
            }
        }
        if show_average {
            for s in &aggregate.segments {
                let points: Vec<[f64; 2]> =
                    s.times.iter().zip(&s.mean).map(|(t, v)| [*t, *v]).collect();
                plot_ui.line(
                    Line::new(average_name, PlotPoints::new(points))
                        .color(average_color)
                        .width(average_width),
                );
            }
        }
        vlines(plot_ui);
    });
    items
}

/// Several CPUs as a heat map: a row per CPU, the first at the top, each
/// moment coloured by its use, with the times of the other graphs.
fn heat_map(ui: &mut Ui, id: &str, lines: &[Series], from: i64, to: i64, height: f32) {
    let p = perf_strings();
    let step = perf_chart::lines_step(lines);
    let start = from as f64;
    let (rows, columns) = perf_chart::heat_rows(lines, start, to as f64, step);
    let count = rows.len();
    // The heat map's rows count from the bottom: the last CPU first.
    let values: Vec<f64> = rows.iter().rev().flatten().copied().collect();
    let base = crate::theme::series(ui.visuals(), 0);
    let names: Vec<String> = lines.iter().map(|l| l.0.clone()).collect();
    let every = count.div_ceil(8).max(1);
    let span = to - from;
    let (axis_names, hover_names) = (names.clone(), names);
    let row_at = move |y: f64| -> Option<usize> {
        let r = y.floor();
        (r >= 0.0 && (r as usize) < count).then(|| count - 1 - r as usize)
    };
    let plot = Plot::new(id)
        .height(height.max(count as f32 * 6.0 + 40.0))
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .include_x(start)
        .include_x(to as f64)
        .include_y(0.0)
        .include_y(count as f64)
        .set_margin_fraction(egui::vec2(0.0, 0.0))
        .show_grid([true, false])
        .x_grid_spacer(time_grid)
        .x_axis_formatter(move |mark: GridMark, _| axis_time(mark.value as i64, span))
        .y_grid_spacer(move |_| {
            (0..count)
                .filter(|c| c % every == 0)
                .map(|c| GridMark {
                    value: (count - 1 - c) as f64 + 0.5,
                    step_size: every as f64,
                })
                .collect()
        })
        .y_axis_formatter(move |mark: GridMark, _| {
            row_at(mark.value)
                .and_then(|r| axis_names.get(r).cloned())
                .unwrap_or_default()
        })
        .label_formatter(move |hover| {
            let position = match hover {
                egui_plot::HoverPosition::NearDataPoint { position, .. }
                | egui_plot::HoverPosition::Elsewhere { position } => position,
            };
            let row = row_at(position.y)?;
            let column = ((position.x - start) / step).floor();
            if column < 0.0 || column as usize >= columns {
                return None;
            }
            let v = rows[row][column as usize];
            let time = start + column * step;
            Some(format!(
                "{}\n{}\n{}",
                hover_names.get(row)?,
                xen_core::format::datetime_utc(time as i64, true),
                if v.is_finite() {
                    value_text(Unit::Percent, v)
                } else {
                    "—".to_owned()
                }
            ))
        });
    plot.show(ui, |plot_ui| {
        plot_ui.add(
            egui_plot::Heatmap::new(values, columns)
                .at(egui_plot::PlotPoint::new(start, 0.0))
                .tile_size(step as f32, 1.0)
                .show_labels(false)
                .custom_mapping(Box::new(move |v| perf_chart::heat_color(base, v, 100.0))),
        );
    });
    perf_chart::heat_key(ui, base, p.heat_low, p.heat_high);
}

/// Time-friendly grid steps (seconds), finest first.
const TIME_STEPS: [i64; 20] = [
    5,
    10,
    15,
    30,
    60,
    120,
    300,
    600,
    900,
    1800,
    3600,
    7200,
    10_800,
    21_600,
    43_200,
    86_400,
    172_800,
    7 * 86_400,
    14 * 86_400,
    30 * 86_400,
];

/// Grid marks on round times: a labelled step giving about six marks, and
/// the next finer step as minor lines.
fn time_grid(input: egui_plot::GridInput) -> Vec<GridMark> {
    let (min, max) = input.bounds;
    let span = (max - min).max(1.0);
    let major_i = TIME_STEPS
        .iter()
        .position(|s| span / *s as f64 <= 7.0)
        .unwrap_or(TIME_STEPS.len() - 1);
    let mut marks = Vec::new();
    for (i, step) in [
        (major_i, TIME_STEPS[major_i]),
        (
            major_i.saturating_sub(1),
            TIME_STEPS[major_i.saturating_sub(1)],
        ),
    ] {
        if i != major_i && step == TIME_STEPS[major_i] {
            continue;
        }
        let mut t = (min / step as f64).ceil() as i64 * step;
        while (t as f64) <= max && marks.len() < 400 {
            let major = i == major_i;
            if major || t % TIME_STEPS[major_i] != 0 {
                marks.push(GridMark {
                    value: t as f64,
                    step_size: step as f64,
                });
            }
            t += step;
        }
    }
    marks
}

/// An axis time label: the time of day for spans up to two days, the date
/// beyond.
fn axis_time(t: i64, span: i64) -> String {
    if span <= 2 * 86_400 {
        clock_utc(t, span < 120)
    } else {
        day_utc(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xapi::{Host, Ref, Vm};

    fn lab() -> ConnectionModel {
        let text = include_str!("../../../tests/fixtures/records.json");
        ConnectionModel::from_database(&serde_json::from_str(text).unwrap())
    }

    #[test]
    fn data_source_names_follow_the_original() {
        let model = lab();
        let host = PerfTarget::Host(Ref::<Host>::new("OpaqueRef:host-0001"));
        assert_eq!(source_name(&model, &host, "cpu3"), "CPU 3");
        assert_eq!(source_name(&model, &host, "memory_free_kib"), "Used Memory");
        assert_eq!(source_name(&model, &host, "pif_eth0_rx"), "NIC 0 Receive");
        assert_eq!(source_name(&model, &host, "pif_eth1_tx"), "NIC 1 Send");
        let vm = PerfTarget::Vm(Ref::<Vm>::new("OpaqueRef:vm-web"));
        assert_eq!(
            source_name(&model, &vm, "memory_internal_free"),
            "Used Memory"
        );
        let names: Vec<String> = performance::default_graphs(&model, &vm)
            .iter()
            .flat_map(|g| g.sources.clone())
            .map(|s| source_name(&model, &vm, &s))
            .collect();
        assert!(
            names
                .iter()
                .any(|n| n.starts_with("Disk ") && n.ends_with(" Read")),
            "{names:?}"
        );
        assert!(
            names
                .iter()
                .any(|n| n.ends_with(" Send") && !n.starts_with("VIF")),
            "{names:?}"
        );
        assert_eq!(source_name(&model, &vm, "something_else"), "something_else");
    }

    #[test]
    fn time_grid_marks_round_times() {
        let marks = time_grid(egui_plot::GridInput {
            bounds: (1_795_628_000.0, 1_795_628_599.0),
            base_step_size: 1.0,
        });
        let major: Vec<i64> = marks
            .iter()
            .filter(|m| m.step_size == 120.0)
            .map(|m| m.value as i64)
            .collect();
        assert!(!major.is_empty() && major.len() <= 7, "{major:?}");
        assert!(major.iter().all(|t| t % 120 == 0));
        let day = time_grid(egui_plot::GridInput {
            bounds: (0.0, 86_399.0),
            base_step_size: 1.0,
        });
        assert!(day.iter().any(|m| m.step_size == 21_600.0));
    }

    #[test]
    fn values_and_ranges() {
        assert_eq!(value_text(Unit::Percent, 42.4), "42%");
        assert_eq!(
            value_text(Unit::Bytes, 4.0 * 1024.0 * 1024.0 * 1024.0),
            "4.0 GB"
        );
        assert_eq!(value_text(Unit::BytesPerSecond, 2048.0), "2 kB/s");
        assert_eq!(value_text(Unit::Plain, 0.5), "0.50");
        assert_eq!(Zoom::TenMinutes.seconds(), 599);
        assert_eq!(
            xen_rrd::Interval::for_width(Zoom::TenMinutes.seconds()),
            xen_rrd::Interval::FiveSeconds
        );
        assert_eq!(
            xen_rrd::Interval::for_width(Zoom::Hour.seconds()),
            xen_rrd::Interval::OneMinute
        );
        assert_eq!(
            xen_rrd::Interval::for_width(Zoom::TwoHours.seconds()),
            xen_rrd::Interval::OneMinute
        );
        assert_eq!(
            xen_rrd::Interval::for_width(Zoom::Day.seconds()),
            xen_rrd::Interval::OneHour
        );
        assert_eq!(
            xen_rrd::Interval::for_width(Zoom::Week.seconds()),
            xen_rrd::Interval::OneHour
        );
        assert_eq!(
            xen_rrd::Interval::for_width(Zoom::Year.seconds()),
            xen_rrd::Interval::OneDay
        );
        assert_eq!(axis_time(1_795_628_969, 599), "17:49");
        assert_eq!(axis_time(1_795_628_969, 119), "17:49:29");
        assert_eq!(axis_time(1_795_628_969, 7199), "17:49");
        assert_eq!(axis_time(1_795_628_969, 86_400 * 7), "Nov 25");
    }
}
