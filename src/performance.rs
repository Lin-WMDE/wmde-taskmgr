// SPDX-License-Identifier: GPL-3.0-only

//! The load page: a rail of devices on the left, the chosen one drawn large on the right.
//!
//! Laid out after `ref/mission-center/cpu-dark.png`: heading and processor model on one line,
//! the time window and the top of the scale labelled above the plot, the tiles filling what
//! is left, and the facts panel down the right. Nothing is drawn under the tiles - the
//! per-core switch lives in the graph's context menu, as it does in the reference.

use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use cosmic::iced::widget::canvas;
use cosmic::iced::widget::text::Wrapping;
use cosmic::iced::{Alignment, Color, Length, Point, Rectangle, mouse};
use cosmic::prelude::*;
use cosmic::widget;
use cosmic::wmde_graph::{Colors, Kind, LINE_DASH, Metrics, Ring, Strip, Style};
use wmde_sysmon::probe::{DeviceRate, Probe, Sample, Sources};

use crate::memory::Report;

use crate::devices::{Catalog, DiskKind, GpuName, LinkKind};
use crate::disk::{Activity, DiskFacts, DiskStats};
use crate::facts::{Facts, Live};
use crate::fl;
use crate::gpu::{Card, Fan, Gpus};
use crate::net::{Duplex, NetFacts};
use crate::wifi::{Band as WifiBand, WifiInfo};

/// Seconds of history, which is what the reference shows and labels.
const WINDOW: usize = 60;

/// Cells of the grid under a curve, across and up.
///
/// A count, not a size. The reference divides a tile into the same grid however large the
/// tile is, so a cell always means one thing - ten seconds across at a window of sixty, a
/// tenth of the scale up - and no stub cell is left over against an edge. A fixed cell side
/// in pixels cannot do either.
const GRID_COLS: u16 = 6;
const GRID_ROWS: u16 = 10;

const PLOT_HEIGHT: f32 = 240.0;
/// A graphics card's utilization graph: two thirds of the others, so that its engines, its
/// temperature and its memory fit under it in a window of the default size. The page cannot
/// scroll instead - a `responsive` plot inside a `scrollable` takes every click in the window.
const GPU_PLOT_HEIGHT: f32 = PLOT_HEIGHT * 2.0 / 3.0;
/// A graphics card's small graphs: engines, temperature, memory.
const GPU_SMALL_HEIGHT: f32 = 64.0;
/// Engine graphs to a row, and the columns of their grid at the quarter width each has.
const ENGINES_PER_ROW: usize = 4;
const ENGINE_GRID_COLS: u16 = 3;
/// A graphics card's memory graphs, under its utilization graph: a third of its height.
const MEMORY_PLOT_HEIGHT: f32 = PLOT_HEIGHT / 3.0;
/// Rows of their grid: a quarter of the scale each, at a cell close to the large plot's shape.
const MEMORY_GRID_ROWS: u16 = 4;
/// A per-core tile never goes below this, however many cores there are.
const TILE_MIN_HEIGHT: f32 = 60.0;
/// Height over width of a per-core tile, measured off `ref/taskman/cpu.png`: 187 by 223.
///
/// `ref/mission-center/cpu-dark.png` draws 149 by 124, which is the same shape to within a
/// pixel. Two references that share no ancestry agreeing is why this is a constant and not a
/// guess. The tiles keep this shape instead of stretching to whatever height the page has
/// left, so the grid ends where it ends.
const TILE_ASPECT: f32 = 187.0 / 223.0;
const THUMB_WIDTH: f32 = 80.0;
const THUMB_HEIGHT: f32 = 54.0;
const RAIL_WIDTH: f32 = 278.0;
const FACTS_WIDTH: f32 = 250.0;
/// The same on a network card's and a graphics card's page, where the values - a MAC, a
/// packet count, a power draw against its limit - are wider.
const DEVICE_KEY_WIDTH: f32 = 112.0;
/// Width of the key column in the facts list, so every value starts on one line.
const FACT_KEY_WIDTH: f32 = 148.0;
/// Gap between rows of the rail. Below any theme step on purpose: at 74 px a row is tall
/// enough that four pixels of air read as a gap between blocks rather than between rows.
const RAIL_GAP: u16 = 2;
/// Characters a rail row's name has room for.
///
/// Measured on the running window rather than guessed: the text column of a row is 177 px -
/// from where the text starts to the divider - and the interface face averages 5.8 px a
/// character, which leaves about twenty-eight once the row's padding and the scrollbar's
/// spacing are taken off. The face is proportional, so this is the average and not a
/// guarantee; a name of wide letters is still cut by the widget, which is what the ellipsis
/// warns about.
const TITLE_CHARS: usize = 28;

/// Columns for `n` per-core tiles: a square-ish grid, never wider than it is tall.
///
/// Four logical processors give two by two, nine three by three, sixteen four by four. For a
/// count between two squares the reference is the tie-breaker: it lays twenty out in **four
/// columns by five rows**, so the floor of the root is taken and not the ceiling. The
/// transpose looked equally reasonable until the reference was measured.
fn tile_columns(n: usize) -> usize {
    n.isqrt().max(1)
}

/// One row of the rail, in the reference's order.
///
/// The processor and the memory are the machine; a disk and a card are one of however many
/// the machine has, and carry their place in the probe's list. That list is sorted by name,
/// so a device plugged in or pulled out moves everything after it: [`follow_device`] moves
/// the selection with its device, by name, on the tick the list changes. A graphics card
/// carries its place in [`Gpus`], which is read once and never changes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Device {
    #[default]
    Cpu,
    Memory,
    Disk(usize),
    Network(usize),
    Gpu(usize),
}

impl Device {
    const fn kind(self) -> Kind {
        match self {
            Self::Cpu => Kind::Cpu,
            Self::Memory => Kind::Memory,
            Self::Disk(_) => Kind::Disk,
            Self::Network(_) => Kind::Network,
            Self::Gpu(_) => Kind::Gpu,
        }
    }

    /// The top of the scale, where the scale has a top worth naming.
    ///
    /// Processor, memory and graphics card are drawn as a share of the whole and stop at a
    /// hundred per cent. Disk and network are drawn against whatever the busiest moment of
    /// the window was, so there is no fixed ceiling to label and none is invented.
    fn scale_top(self) -> Option<String> {
        matches!(self, Self::Cpu | Self::Memory | Self::Gpu(_)).then(|| percent(1.0))
    }
}

/// The rail for a machine with this many disks, network cards and graphics cards.
///
/// Graphics cards come last, where the reference puts them.
fn rail(disks: usize, nets: usize, gpus: usize) -> Vec<Device> {
    let mut out = Vec::with_capacity(2 + disks + nets + gpus);
    out.push(Device::Cpu);
    out.push(Device::Memory);
    out.extend((0..disks).map(Device::Disk));
    out.extend((0..nets).map(Device::Network));
    out.extend((0..gpus).map(Device::Gpu));
    out
}

/// Cuts a name that will not fit and marks the cut, so that a clipped name reads as clipped
/// and not as the whole of it.
///
/// The ellipsis is one character - the same one the rest of the stack writes - and it takes
/// the place of the last character kept, not a place of its own.
fn elide(text: &str, chars: usize) -> String {
    if chars == 0 || text.chars().count() <= chars {
        return text.to_owned();
    }
    let head: String = text.chars().take(chars - 1).collect();
    format!("{}…", head.trim_end())
}

/// Keeps a selection pointing at something that still exists: a number past the end of its
/// list falls to the processor, the one row that is always there. Disks and network cards
/// have been moved to their new places by [`follow_device`] before this runs.
const fn valid(device: Device, disks: usize, nets: usize, gpus: usize) -> Device {
    match device {
        Device::Disk(i) if i >= disks => Device::Cpu,
        Device::Network(i) if i >= nets => Device::Cpu,
        Device::Gpu(i) if i >= gpus => Device::Cpu,
        other => other,
    }
}

/// What the context menu over the graph offers.
///
/// Both entries carry the state they set rather than a toggle: a menu that says
/// "За логічними процесорами" and flips to the opposite of whatever is showing would read
/// as a command in one state and as a label in the other.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Action {
    PerCore,
    Overall,
}

impl widget::menu::Action for Action {
    type Message = Message;

    fn message(&self) -> Self::Message {
        Message::PerCore(matches!(self, Self::PerCore))
    }
}

#[derive(Clone, Debug)]
pub enum Message {
    Select(Device),
    /// One graph per logical processor, or one for the machine.
    PerCore(bool),
}

/// One ring per graph kind, which is the shape [`Strip`] indexes.
type Rings = [Ring; Kind::COUNT];

fn rings() -> Rings {
    std::array::from_fn(|i| Ring::new(Kind::ALL[i].bands().len(), WINDOW))
}

/// One graphics card's histories: how busy it is, how hot, how full its own memory is, and
/// how much of the machine's memory it holds. All four are `Kind::Gpu`, so all four take the
/// card's colour.
struct GpuHistory {
    busy: Rings,
    /// One per engine class the card has reported, in the order first seen.
    engines: Vec<(Box<str>, Rings)>,
    /// Redrawn from `celsius` every tick, as a share of `temperature_top`.
    temperature: Rings,
    dedicated: Rings,
    shared: Rings,
    /// The last minute of temperatures in degrees, oldest first.
    celsius: VecDeque<f32>,
    /// The top of the temperature scale, in degrees.
    temperature_top: f32,
}

impl GpuHistory {
    fn new() -> Self {
        Self {
            busy: rings(),
            engines: Vec::new(),
            temperature: rings(),
            dedicated: rings(),
            shared: rings(),
            celsius: VecDeque::with_capacity(WINDOW),
            temperature_top: TEMPERATURE_TOP,
        }
    }

    /// Takes a temperature in, and redraws the graph against the scale the window now needs.
    ///
    /// The scale moves with the window, so every column already in the ring would be drawn
    /// against the wrong top: the ring is refilled from the degrees rather than appended to.
    fn push_temperature(&mut self, celsius: f32) {
        if self.celsius.len() == WINDOW {
            self.celsius.pop_front();
        }
        self.celsius.push_back(celsius);
        self.temperature_top = temperature_top(self.celsius.iter().copied());
        let gpu = Kind::Gpu.index();
        self.temperature[gpu] = Ring::new(Kind::Gpu.bands().len(), WINDOW);
        for celsius in &self.celsius {
            self.temperature[gpu].push(&[(celsius / self.temperature_top).clamp(0.0, 1.0)]);
        }
    }
}

/// The temperature scale stops at a hundred degrees, where no card in normal work goes.
const TEMPERATURE_TOP: f32 = 100.0;

/// The top of the temperature scale for a window of readings: a hundred degrees, or past it
/// the hottest reading rounded up to whole tens - 103 draws against 110. Back to a hundred
/// once the hot readings have left the window.
fn temperature_top(celsius: impl IntoIterator<Item = f32>) -> f32 {
    let peak = celsius.into_iter().fold(0.0_f32, f32::max);
    if peak <= TEMPERATURE_TOP {
        TEMPERATURE_TOP
    } else {
        (peak / 10.0).ceil() * 10.0
    }
}

/// `used` as a share of `total`, held to the scale.
fn share(used: u64, total: u64) -> f32 {
    (used as f64 / total.max(1) as f64).clamp(0.0, 1.0) as f32
}

/// Pushes this tick onto one history per device. The sets stand in the probe's order already:
/// [`follow`] has moved them on the tick the list changed.
fn push_devices(sets: &mut [Rings], kind: Kind, meters: &[DeviceRate]) {
    for (set, meter) in sets.iter_mut().zip(meters) {
        set[kind.index()].push(&[meter.rate[0] as f32, meter.rate[1] as f32]);
    }
}

/// Moves each device's set to the place the device has in `new`, matched by name. A device
/// new to the list starts empty, and one gone from it takes its history away: a stick pulled
/// out and another put in under the same length of list never share a graph.
fn follow<T>(sets: Vec<T>, old: &[Box<str>], new: &[&str], fresh: impl Fn() -> T) -> Vec<T> {
    let mut sets: Vec<Option<T>> = sets.into_iter().map(Some).collect();
    new.iter()
        .map(|name| {
            old.iter()
                .position(|seen| **seen == **name)
                .and_then(|i| sets.get_mut(i))
                .and_then(Option::take)
                .unwrap_or_else(&fresh)
        })
        .collect()
}

/// The selection after the disk and network lists changed under it: the same device at its
/// new place, or the processor when the device is gone.
fn follow_device(
    device: Device,
    disks: (&[Box<str>], &[&str]),
    nets: (&[Box<str>], &[&str]),
) -> Device {
    let find = |(old, new): (&[Box<str>], &[&str]), i: usize| {
        let name = old.get(i)?;
        new.iter().position(|now| **now == **name)
    };
    match device {
        Device::Disk(i) => find(disks, i).map_or(Device::Cpu, Device::Disk),
        Device::Network(i) => find(nets, i).map_or(Device::Cpu, Device::Network),
        other => other,
    }
}

/// Whether a list of names is still the one the histories were matched to.
fn same_names(seen: &[Box<str>], now: &[&str]) -> bool {
    seen.len() == now.len() && seen.iter().zip(now).all(|(a, b)| **a == **b)
}

/// One colour per device, taken from the theme's roles.
///
/// The panel applet colours a band by **what the load is** - user against system against
/// iowait - because in twenty pixels of height that is the only question worth answering.
/// A window has room to draw each device apart, and then the colour is free to mean the
/// device instead, which is what both the reference and every task manager before it does.
///
/// One `Colors` covers all four because the first band of each kind is a different band:
/// `CpuUser`, `MemUsed`, `NetIn`, `DiskRead`. Under [`Style::Curve`] the curve, its fill and
/// its grid all take the colour of that first band whatever else is stacked under it, so
/// nothing else needs overriding.
///
/// The colour is of the kind and not of the device: every disk is drawn green and every card
/// red, however many there are. The reference does the same, and a palette of four roles has
/// no second green to give the second drive anyway. The graphics card is the fifth kind and
/// has no role of its own; it takes `accent_purple`, the one named colour of the palette the
/// four roles leave free.
fn device_colors() -> Colors {
    let theme = cosmic::theme::active();
    let palette = theme.cosmic();
    let mut colors = Colors::default();
    for (kind, color) in [
        (Kind::Cpu, palette.accent_color()),
        (Kind::Memory, palette.warning_color()),
        (Kind::Disk, palette.success_color()),
        (Kind::Network, palette.destructive_color()),
        (Kind::Gpu, palette.palette.accent_purple),
    ] {
        colors.bands[kind.bands()[0] as usize] = Some(Color::from(color));
    }
    colors
}

pub struct Performance {
    probe: Probe,
    last: Sample,
    history: Rings,
    /// One set per logical processor, filled only while the per-core view is on.
    cores: Vec<Rings>,
    /// One set per disk and one per network card, in the probe's order.
    disks: Vec<Rings>,
    nets: Vec<Rings>,
    /// The names those sets, `disk_active` and the selection were last matched to.
    disk_names: Vec<Box<str>>,
    net_names: Vec<Box<str>>,
    /// Each disk's active time, as a share in its first band, beside `disks`.
    disk_active: Vec<Rings>,
    disk_stats: DiskStats,
    /// Each disk's active time and response time over the last tick, in `disks` order.
    disk_activity: Vec<Option<Activity>>,
    /// The disk on screen: what lives on it, keyed by its node.
    disk_facts: Option<(Box<str>, DiskFacts)>,
    /// The graphics cards, found once, and a history for each in the same order.
    gpus: Gpus,
    gpu_history: Vec<GpuHistory>,
    /// What each card is called, read from `pci.ids` on the first tick.
    gpu_names: Vec<Option<GpuName>>,
    /// The network card on screen, read every tick: keyed by its node so a reading never
    /// lands on the card selected after it was taken.
    net_facts: Option<(Box<str>, NetFacts)>,
    /// Its wireless connection, handed in by the application from NetworkManager.
    wifi: Option<(Box<str>, WifiInfo)>,
    /// The rail as it stands: the two machine-wide rows, then a row per device.
    devices: Vec<Device>,
    /// What those disks and cards are. Read once each, when they first appear.
    catalog: Catalog,
    /// A cache per plot: the large one, then the rail thumbnails, then the core tiles.
    caches: Vec<canvas::Cache>,
    /// Rebuilt every tick: the palette moves when the theme does, and a colour taken once at
    /// start-up would keep the old theme's accent for the life of the window.
    colors: Colors,
    pub device: Device,
    pub per_core: bool,
    /// What the machine is, read once.
    facts: Facts,
    /// What the memory modules are, read once. `None` on a machine whose firmware lists
    /// none, and on one where the collector unit never ran.
    modules: Option<Report>,
    /// The two figures of the facts panel that do not sit still.
    live: Live,
    speed_khz: Option<u64>,
    /// Degrees Celsius of the processor package, where it has a sensor.
    cpu_temperature: Option<f32>,
    handles: Option<u64>,
    /// Processes and threads as of the last walk, handed in by the application: this half
    /// samples the machine, not `/proc/*/`.
    pub counts: (usize, u32),
}

impl Default for Performance {
    fn default() -> Self {
        Self::new()
    }
}

impl Performance {
    #[must_use]
    pub fn new() -> Self {
        Self {
            probe: Probe::new(),
            last: Sample::default(),
            history: rings(),
            cores: Vec::new(),
            disks: Vec::new(),
            nets: Vec::new(),
            disk_names: Vec::new(),
            net_names: Vec::new(),
            disk_active: Vec::new(),
            disk_stats: DiskStats::default(),
            disk_activity: Vec::new(),
            disk_facts: None,
            gpus: Gpus::new(),
            gpu_history: Vec::new(),
            gpu_names: Vec::new(),
            net_facts: None,
            wifi: None,
            // The two rows that are there before anything has been sampled. The first tick
            // adds the devices.
            devices: rail(0, 0, 0),
            catalog: Catalog::default(),
            caches: (0..=2).map(|_| canvas::Cache::new()).collect(),
            colors: device_colors(),
            device: Device::default(),
            // The reference opens on the tiles, and a machine busy on one core out of sixteen
            // reads as idle on the aggregate.
            per_core: true,
            facts: Facts::load(),
            modules: Report::load(),
            live: Live::new(),
            speed_khz: None,
            cpu_temperature: None,
            handles: None,
            counts: (0, 0),
        }
    }

    /// Read every source once and push a column onto each history.
    pub fn tick(&mut self) {
        let want = Sources {
            cpu: true,
            cpu_cores: self.per_core,
            memory: true,
            // The memory page prints available, committed and the slab; the strip in the
            // panel never does, which is why this is a flag and not always on.
            memory_detail: true,
            network: true,
            swap: true,
            load: false,
            disk: true,
        };
        let s = self.probe.sample(want);
        self.last = s;

        self.colors = device_colors();
        self.speed_khz = self.live.speed_khz();
        self.cpu_temperature = self.live.temperature();
        self.handles = Live::handles();

        let total = s.mem_total.max(1) as f32;
        self.history[Kind::Cpu.index()].push(&cpu_lines(&s.cpu));
        self.history[Kind::Memory.index()].push(&[
            s.mem[0] as f32 / total,
            s.mem[1] as f32 / total,
            s.mem[2] as f32 / total,
        ]);
        // The machine-wide disk and network rings are left alone: the rail draws one row per
        // device, and nothing is left to draw their sum. The panel applet still does, out of
        // its own probe.
        let disk_names: Vec<&str> = self
            .probe
            .disks()
            .iter()
            .map(|meter| &*meter.name)
            .collect();
        let net_names: Vec<&str> = self.probe.nets().iter().map(|meter| &*meter.name).collect();
        // The lists are sorted by name, so hardware coming or going moves the devices after
        // it: the histories and the selection follow their device by name.
        if !same_names(&self.disk_names, &disk_names) || !same_names(&self.net_names, &net_names) {
            self.device = follow_device(
                self.device,
                (&self.disk_names, &disk_names),
                (&self.net_names, &net_names),
            );
            self.disks = follow(
                std::mem::take(&mut self.disks),
                &self.disk_names,
                &disk_names,
                rings,
            );
            self.disk_active = follow(
                std::mem::take(&mut self.disk_active),
                &self.disk_names,
                &disk_names,
                rings,
            );
            self.nets = follow(
                std::mem::take(&mut self.nets),
                &self.net_names,
                &net_names,
                rings,
            );
            self.disk_names = disk_names.iter().map(|name| Box::from(*name)).collect();
            self.net_names = net_names.iter().map(|name| Box::from(*name)).collect();
        }
        self.catalog.refresh(&disk_names, &net_names);
        push_devices(&mut self.disks, Kind::Disk, self.probe.disks());
        push_devices(&mut self.nets, Kind::Network, self.probe.nets());

        self.disk_activity = self.disk_stats.sample(&disk_names, Instant::now());
        for (set, activity) in self.disk_active.iter_mut().zip(&self.disk_activity) {
            if let Some(activity) = activity {
                set[Kind::Disk.index()].push(&[activity.active, 0.0]);
            }
        }

        self.gpus.sample(Instant::now());
        let cards = self.gpus.cards();
        if self.gpu_history.len() != cards.len() {
            self.gpu_history = (0..cards.len()).map(|_| GpuHistory::new()).collect();
            let devices: Vec<_> = cards.iter().map(|card| card.device.as_path()).collect();
            self.gpu_names = crate::devices::gpu_names(&devices);
        }
        // A card with nothing to report gets no column at all rather than a zero: an empty
        // graph says "unknown", a flat line would say "idle". Shared memory without a limit
        // of its own - an Intel card's - is drawn against the machine's memory.
        let gpu = Kind::Gpu.index();
        for (history, card) in self.gpu_history.iter_mut().zip(cards) {
            if let Some(busy) = card.busy {
                history.busy[gpu].push(&[busy]);
            }
            // An engine reported once keeps its graph: a class with no client this tick was
            // idle, and is drawn so.
            if !card.engines.is_empty() {
                for engine in &card.engines {
                    if !history
                        .engines
                        .iter()
                        .any(|(class, _)| **class == *engine.class)
                    {
                        history.engines.push((engine.class.clone(), rings()));
                    }
                }
                for (class, set) in &mut history.engines {
                    let busy = card
                        .engines
                        .iter()
                        .find(|engine| engine.class == *class)
                        .map_or(0.0, |engine| engine.busy);
                    set[gpu].push(&[busy]);
                }
            }
            if let Some(celsius) = card.temperature {
                history.push_temperature(celsius);
            }
            if let Some((used, total)) = card.memory {
                history.dedicated[gpu].push(&[share(used, total)]);
            }
            if let Some((used, limit)) = card.shared {
                let limit = limit.unwrap_or(s.mem_total);
                history.shared[gpu].push(&[share(used, limit)]);
            }
        }

        let devices = rail(self.disks.len(), self.nets.len(), self.gpu_history.len());
        if devices != self.devices {
            self.devices = devices;
            self.device = valid(
                self.device,
                self.disks.len(),
                self.nets.len(),
                self.gpu_history.len(),
            );
        }
        self.refresh_net();
        self.refresh_disk();

        if self.per_core {
            let cores = self.probe.cpu_cores().len();
            if self.cores.len() != cores {
                self.cores = (0..cores).map(|_| rings()).collect();
            }
            for (i, set) in self.cores.iter_mut().enumerate() {
                set[Kind::Cpu.index()].push(&cpu_lines(&self.probe.cpu_cores()[i]));
            }
        } else {
            self.cores.clear();
        }

        // The large plot, a thumbnail per rail row, a tile per core, and the small graphs of
        // the page last: a graphics card's three and its engines, a disk's one.
        let engines = self
            .gpu_history
            .iter()
            .map(|history| history.engines.len())
            .max()
            .unwrap_or(0);
        let needed = 1 + self.devices.len() + self.cores.len() + 3 + engines;
        while self.caches.len() < needed {
            self.caches.push(canvas::Cache::new());
        }
        // A cache holds the last drawing; a new sample makes every one of them stale.
        for cache in &self.caches {
            cache.clear();
        }
    }

    /// Throw away every cached drawing.
    ///
    /// A `canvas::Cache` is keyed by the bounds it was drawn at, and every large plot has the
    /// same bounds - so a cache still holding the previous device's curve is handed back
    /// verbatim for the new one.
    pub fn invalidate(&self) {
        for cache in &self.caches {
            cache.clear();
        }
    }

    /// One plot, sized to whatever the layout gives it.
    ///
    /// Wrapped in `responsive` because [`Strip`] is a fixed-size widget: it has to be told a
    /// width, and the width is only known once the row around it has been laid out.
    fn plot<'a>(
        &'a self,
        kind: Kind,
        history: &'a Rings,
        cache: usize,
        height: f32,
        style: Style,
        ceiling: Option<f32>,
    ) -> Element<'a, Message> {
        let cache = &self.caches[cache.min(self.caches.len() - 1)];
        widget::responsive(move |size| {
            let strip = Strip::new(
                &Kind::ALL[kind.index()..=kind.index()],
                history,
                &self.colors,
                cache,
                Metrics {
                    horizontal: true,
                    length: size.width.max(1.0),
                    thickness: height,
                    gap: 0.0,
                },
            )
            .style(style)
            .lines(graph_lines(kind));
            match ceiling {
                Some(top) => strip.ceiling(top).into(),
                None => strip.into(),
            }
        })
        .height(Length::Fixed(height))
        .into()
    }

    /// A rail thumbnail, at the size the rail gives every one of them.
    ///
    /// Not `responsive` like the large plot, and that is not an optimization: a `responsive`
    /// inside a `scrollable` is laid out against an unbounded height, hands back a size the
    /// widget cannot use, and the mismatch takes the whole window's mouse handling with it -
    /// the rail highlights under the pointer and nothing anywhere answers a click. The
    /// thumbnail is eighty by fifty-four whatever the window does, so there is nothing to
    /// measure.
    fn thumb<'a>(&'a self, kind: Kind, history: &'a Rings, cache: usize) -> Element<'a, Message> {
        Strip::new(
            &Kind::ALL[kind.index()..=kind.index()],
            history,
            &self.colors,
            &self.caches[cache.min(self.caches.len() - 1)],
            Metrics {
                horizontal: true,
                length: THUMB_WIDTH,
                thickness: THUMB_HEIGHT,
                gap: 0.0,
            },
        )
        // No grid in a thumbnail: the reference draws none, and six by ten inside eighty by
        // fifty-four pixels would be a hatch rather than a grid.
        .style(graph_style(kind, 1, 1))
        .lines(graph_lines(kind))
        .into()
    }

    pub fn view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();

        let titles = self.titles();
        let mut rail = widget::column::with_capacity(self.devices.len()).spacing(RAIL_GAP);
        for (i, device) in self.devices.iter().copied().enumerate() {
            let thumb = self.thumb(device.kind(), self.rings_of(device), 1 + i);
            let entry = widget::row::with_capacity(2)
                .spacing(spacing.space_xs)
                .align_y(Alignment::Center)
                .push(widget::container(thumb).width(Length::Fixed(THUMB_WIDTH)))
                .push(
                    // Three lines, as the reference has: what the device is called, what it
                    // is, and what it is doing. None of them wraps - a wrapped line makes one
                    // row taller than its neighbours and the rail stops reading as a list.
                    widget::column::with_capacity(3)
                        .push(widget::text::body(titles[i].clone()).wrapping(Wrapping::None))
                        .push(widget::text::caption(self.detail(device)).wrapping(Wrapping::None))
                        .push(widget::text::caption(self.reading(device)).wrapping(Wrapping::None)),
                );
            rail = rail.push(
                widget::button::custom(entry)
                    .width(Length::Fill)
                    .padding(spacing.space_xxs)
                    .selected(self.device == device)
                    .class(if self.device == device {
                        selected_row()
                    } else {
                        cosmic::theme::Button::ListItem([0.0; 4])
                    })
                    .on_press(Message::Select(device)),
            );
        }

        // Heading line: the device on the left, what it is on the right, against the far edge
        // of the plot. The processor model used to sit in the facts panel, where it cost a
        // row of a column that has rows to spare; a disk and a card put there what the rail
        // row has no width for - the drive's node and size, the card's full name.
        // The heading has the width the rail has not, so it carries the name whole.
        // A gap between the two, so that a long name on either side never runs into the other.
        let mut heading = widget::row::with_capacity(3)
            .align_y(Alignment::Center)
            .spacing(spacing.space_s)
            .push(widget::text::title3(self.heading_title(self.device)))
            .push(widget::Space::new().width(Length::Fill));
        let aside = self.aside(self.device);
        if !aside.is_empty() {
            // Right-aligned so a name long enough to wrap - an older card's seventy characters
            // from `pci.ids` - still sits against the far edge rather than against the title.
            heading = heading.push(widget::text::body(aside).align_x(Alignment::End));
        }

        // Axis labels, above the plot and not below it: the window on the left, the top of
        // the scale on the right.
        let mut labels = widget::row::with_capacity(3)
            .push(widget::text::caption(last_seconds()))
            .push(widget::Space::new().width(Length::Fill));
        if let Some(top) = self.device.scale_top() {
            labels = labels.push(widget::text::caption(top));
        }

        let graph: Element<'_, Message> =
            if self.device == Device::Cpu && self.per_core && !self.cores.is_empty() {
                self.core_tiles(spacing.space_xxs)
            } else {
                self.plot(
                    self.device.kind(),
                    self.rings_of(self.device),
                    0,
                    if matches!(self.device, Device::Gpu(_)) {
                        GPU_PLOT_HEIGHT
                    } else {
                        PLOT_HEIGHT
                    },
                    graph_style(self.device.kind(), GRID_COLS, GRID_ROWS),
                    None,
                )
            };
        let graph = if self.device == Device::Cpu {
            widget::context_menu(graph, Some(self.graph_menu())).into()
        } else {
            graph
        };

        let mut main = widget::column::with_capacity(4)
            .spacing(spacing.space_xxs)
            .push(heading)
            .push(labels)
            .push(graph);
        if self.device == Device::Memory {
            main = main.push(self.memory_panel());
        }
        if let Device::Gpu(i) = self.device {
            for element in self.gpu_graphs(i) {
                main = main.push(element);
            }
        }
        if let Device::Disk(i) = self.device {
            for element in self.disk_graphs(i) {
                main = main.push(element);
            }
        }

        // The rail scrolls: a machine with six drives has eight rows at seventy-four pixels,
        // which is more than the window has. The spacing keeps the text out from under the
        // bar, and only while the bar is showing - the usual four rows keep the full width.
        let rail = rail
            .apply(widget::scrollable)
            .spacing(spacing.space_xxxs)
            .height(Length::Fill);

        let mut row = widget::row::with_capacity(4)
            .push(widget::container(rail).width(Length::Fixed(RAIL_WIDTH)))
            .push(widget::divider::vertical::default())
            .push(
                widget::container(main)
                    .width(Length::Fill)
                    // Fill, so `core_tiles` is handed the height the page actually has. It
                    // needs a real number: the tiles keep their shape until the shape would
                    // push the grid off the bottom, and that test is against this height.
                    .height(Length::Fill)
                    .padding(spacing.space_s),
            );
        let facts = match self.device {
            Device::Cpu => Some(self.facts_panel()),
            Device::Gpu(i) => self
                .gpus
                .cards()
                .get(i)
                .map(|card| gpu_panel(card, self.gpu_name(Device::Gpu(i)))),
            Device::Network(i) => Some(self.net_panel(i)),
            Device::Disk(i) => Some(self.disk_panel(i)),
            _ => None,
        };
        if let Some(facts) = facts {
            row = row.push(
                widget::container(facts)
                    .width(Length::Fixed(FACTS_WIDTH))
                    .padding(spacing.space_s),
            );
        }
        row.into()
    }

    /// Under the memory plot: what the memory is doing on the left, what the modules are on
    /// the right, and one line per slot beneath them.
    ///
    /// The reference puts the same two blocks in the same place - `ref/taskman/memory\.png`.
    /// The hardware half is drawn only when the collector left a report; a machine whose
    /// firmware lists no memory devices, and every virtual machine, gets the left half alone.
    fn memory_panel(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let s = &self.last;
        let detail = s.mem_detail;

        let pair = |label: String, value: String| {
            widget::column::with_capacity(2)
                .push(widget::text::caption(label).wrapping(Wrapping::None))
                .push(widget::text::heading(value).wrapping(Wrapping::None))
                .apply(Element::from)
        };
        let line = |label: String, value: String| {
            widget::row::with_capacity(2)
                .push(
                    widget::text::caption(label)
                        .wrapping(Wrapping::None)
                        .width(Length::Fixed(FACT_KEY_WIDTH)),
                )
                .push(widget::text::caption(value).wrapping(Wrapping::None))
        };

        let mut figures = widget::column::with_capacity(3).spacing(spacing.space_xxs);
        figures = figures.push(group(vec![
            pair(fl!("fact-mem-in-use"), size(s.mem[0])),
            pair(fl!("fact-mem-available"), size(detail.available)),
        ]));
        if detail.commit_limit > 0 {
            figures = figures.push(group(vec![
                pair(
                    fl!("fact-mem-committed"),
                    fl!(
                        "fact-mem-committed-value",
                        used = size(detail.committed),
                        limit = size(detail.commit_limit)
                    ),
                ),
                pair(fl!("fact-mem-cached"), size(s.mem[2])),
            ]));
        }
        if s.swap_total > 0 {
            figures = figures.push(group(vec![pair(
                fl!("fact-mem-swap"),
                fl!(
                    "fact-mem-committed-value",
                    used = size(s.swap_used),
                    limit = size(s.swap_total)
                ),
            )]));
        }

        let mut row = widget::row::with_capacity(2)
            .spacing(spacing.space_s)
            .push(figures)
            .push(widget::Space::new().width(Length::Fill));
        let mut column = widget::column::with_capacity(3).spacing(spacing.space_s);

        let Some(modules) = &self.modules else {
            return column.push(row).into();
        };

        // The hardware column: every row left out when the firmware has nothing to put in it.
        let mut hardware = widget::column::with_capacity(5).spacing(spacing.space_xxxs);
        if let Some((now, max)) = modules.speed() {
            hardware = hardware.push(line(
                fl!("fact-mem-speed"),
                match max {
                    Some(max) => fl!("fact-mem-speed-rated", now = now, max = max),
                    None => fl!("fact-mem-speed-value", value = now),
                },
            ));
        }
        hardware = hardware.push(line(
            fl!("fact-mem-slots"),
            fl!(
                "fact-mem-slots-value",
                used = modules.used(),
                total = modules.slots()
            ),
        ));
        if let Some(kind) = modules.kind() {
            hardware = hardware.push(line(fl!("fact-mem-kind"), kind));
        }
        if let Some(form) = modules.form_factor() {
            hardware = hardware.push(line(fl!("fact-mem-form-factor"), form));
        }
        if let Some(channels) = modules.channels() {
            hardware = hardware.push(line(fl!("fact-mem-channels"), channels.to_string()));
        }
        row = row.push(widget::container(hardware).width(Length::Fixed(FACTS_WIDTH)));
        column = column.push(row);

        // One line per populated slot. Empty slots are counted above and not listed: a row
        // that says only "DIMM_B2" carries nothing the slot count did not already say.
        let mut list = widget::column::with_capacity(modules.slots() + 1)
            .spacing(spacing.space_xxxs)
            .push(widget::text::heading(fl!("fact-mem-modules")));
        for module in modules.modules.iter().filter(|m| m.populated()) {
            let mut what = size(module.size);
            if !module.kind.is_empty() {
                what.push(' ');
                what.push_str(&module.kind);
                if let Some(speed) = module.speed_now {
                    what.push('-');
                    what.push_str(&speed.to_string());
                }
            }
            for extra in [&module.vendor, &module.part] {
                if !extra.is_empty() {
                    what.push_str(", ");
                    what.push_str(extra);
                }
            }
            list = list.push(line(module.locator.clone(), what));
        }
        column.push(list).into()
    }

    /// Under a card's utilization graph: its temperature, its own memory, then its share of the
    /// machine's - the order of the facts column - each with its label and its scale above it,
    /// and each only where the driver reports it. An Intel card has no sensor and no memory of
    /// its own, and NVML does not report shared memory, so any of them may be missing.
    fn gpu_graphs(&self, i: usize) -> Vec<Element<'_, Message>> {
        let (Some(card), Some(history)) = (self.gpus.cards().get(i), self.gpu_history.get(i))
        else {
            return Vec::new();
        };
        let first = 1 + self.devices.len() + self.cores.len();
        let graphs = [
            (
                fl!("fact-temperature"),
                card.temperature.map(|_| {
                    fl!(
                        "temperature-c",
                        value = format!("{:.0}", history.temperature_top)
                    )
                }),
                &history.temperature,
            ),
            (
                fl!("fact-gpu-memory"),
                card.memory.map(|(_, total)| size(total)),
                &history.dedicated,
            ),
            (
                fl!("fact-gpu-shared"),
                card.shared
                    .map(|(_, limit)| size(limit.unwrap_or(self.last.mem_total))),
                &history.shared,
            ),
        ];
        let mut out = Vec::with_capacity(8);
        out.extend(self.engine_rows(card, history, first + graphs.len()));
        for (n, (label, top, history)) in graphs.into_iter().enumerate() {
            let Some(top) = top else {
                continue;
            };
            out.push(
                widget::row::with_capacity(3)
                    .push(widget::text::caption(label))
                    .push(widget::Space::new().width(Length::Fill))
                    .push(widget::text::caption(top))
                    .into(),
            );
            out.push(self.plot(
                Kind::Gpu,
                history,
                first + n,
                GPU_SMALL_HEIGHT,
                Style::Curve {
                    cols: GRID_COLS,
                    rows: MEMORY_GRID_ROWS,
                },
                None,
            ));
        }
        out
    }

    /// A card's engines, `ENGINES_PER_ROW` graphs to a row in a fixed order - 3D, compute,
    /// copy, the video engines - each with its name and its share now above it.
    fn engine_rows<'a>(
        &'a self,
        card: &'a Card,
        history: &'a GpuHistory,
        cache: usize,
    ) -> Vec<Element<'a, Message>> {
        let spacing = cosmic::theme::spacing();
        let mut order: Vec<usize> = (0..history.engines.len()).collect();
        order.sort_by_key(|&n| engine_rank(&history.engines[n].0));
        order
            .chunks(ENGINES_PER_ROW)
            .map(|chunk| {
                let mut row = widget::row::with_capacity(ENGINES_PER_ROW)
                    .spacing(spacing.space_xxs)
                    .width(Length::Fill);
                for slot in 0..ENGINES_PER_ROW {
                    let Some(&n) = chunk.get(slot) else {
                        // The last row is padded, not stretched: a card with five engines
                        // does not draw its fifth four times as wide.
                        row = row.push(widget::Space::new().width(Length::FillPortion(1)));
                        continue;
                    };
                    let (class, rings) = &history.engines[n];
                    // A class with no client this tick was idle and is drawn at zero; the figure
                    // says the same. Only before the first interval is there nothing to say.
                    let now = if card.engines.is_empty() {
                        fl!("no-value")
                    } else {
                        percent(
                            card.engines
                                .iter()
                                .find(|engine| engine.class == *class)
                                .map_or(0.0, |engine| engine.busy),
                        )
                    };
                    let tile = widget::column::with_capacity(2)
                        .push(
                            widget::row::with_capacity(3)
                                .push(
                                    widget::text::caption(engine_label(class))
                                        .wrapping(Wrapping::None),
                                )
                                .push(widget::Space::new().width(Length::Fill))
                                .push(widget::text::caption(now).wrapping(Wrapping::None)),
                        )
                        .push(self.plot(
                            Kind::Gpu,
                            rings,
                            cache + n,
                            GPU_SMALL_HEIGHT,
                            Style::Curve {
                                cols: ENGINE_GRID_COLS,
                                rows: MEMORY_GRID_ROWS,
                            },
                            None,
                        ));
                    row = row.push(widget::container(tile).width(Length::FillPortion(1)));
                }
                row.into()
            })
            .collect()
    }

    /// Shows `device`, and reads a network card's details straight away rather than leaving
    /// the page without them until the next tick.
    pub fn select(&mut self, device: Device) {
        self.device = device;
        self.refresh_net();
        self.refresh_disk();
    }

    /// The network card on screen gets its details read; any other device clears them.
    fn refresh_net(&mut self) {
        self.net_facts = match self.device {
            Device::Network(_) => {
                let node = self.node(self.device);
                (!node.is_empty()).then(|| (node.into(), NetFacts::read(node)))
            }
            _ => None,
        };
    }

    /// The disk on screen gets what lives on it read; any other device clears it.
    fn refresh_disk(&mut self) {
        self.disk_facts = match self.device {
            Device::Disk(_) => {
                let node = self.node(self.device);
                (!node.is_empty()).then(|| (node.into(), DiskFacts::read(node)))
            }
            _ => None,
        };
    }

    /// Under a disk's transfer graph: its active time, against a fixed hundred per cent in
    /// the disk's colour.
    fn disk_graphs(&self, i: usize) -> Vec<Element<'_, Message>> {
        let Some(history) = self.disk_active.get(i) else {
            return Vec::new();
        };
        vec![
            widget::row::with_capacity(3)
                .push(widget::text::caption(fl!("fact-disk-active")))
                .push(widget::Space::new().width(Length::Fill))
                .push(widget::text::caption(percent(1.0)))
                .into(),
            self.plot(
                Kind::Disk,
                history,
                1 + self.devices.len() + self.cores.len(),
                MEMORY_PLOT_HEIGHT,
                Style::Curve {
                    cols: GRID_COLS,
                    rows: MEMORY_GRID_ROWS,
                },
                Some(1.0),
            ),
        ]
    }

    /// The facts column of a disk: the rates with their legend, how busy it is and how fast
    /// it answers, then what it is and what lives on it.
    fn disk_panel(&self, i: usize) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let device = Device::Disk(i);
        let node = self.node(device);
        let disk = self.catalog.disk(node);
        let facts = self
            .disk_facts
            .as_ref()
            .filter(|(at, _)| **at == *node)
            .map(|(_, facts)| facts);
        let activity = self.disk_activity.get(i).copied().flatten();
        let rates = self
            .probe
            .disks()
            .get(i)
            .map_or([0.0; 2], |meter| meter.rate);
        let color = self.colors.bands[Kind::Disk.bands()[0] as usize].unwrap_or(Color::WHITE);

        let pair = |label: String, value: String| {
            widget::column::with_capacity(2)
                .push(widget::text::caption(label).wrapping(Wrapping::None))
                .push(widget::text::heading(value).wrapping(Wrapping::None))
                .apply(Element::from)
        };
        let legend = |label: String, value: String, dashed: bool| {
            legend_pair(
                label,
                value,
                LineSample { color, dashed },
                spacing.space_xxs,
            )
        };
        let line = |label: String, value: String| {
            widget::row::with_capacity(2)
                .push(
                    widget::text::caption(label)
                        .wrapping(Wrapping::None)
                        .width(Length::Fixed(DEVICE_KEY_WIDTH)),
                )
                .push(widget::text::caption(value).wrapping(Wrapping::WordOrGlyph))
        };
        let yes_no = |yes: bool| if yes { fl!("fact-yes") } else { fl!("fact-no") };

        let mut panel = widget::column::with_capacity(5)
            .spacing(spacing.space_xxs)
            .push(group(vec![
                legend(fl!("disk-read"), rate(rates[0]), false),
                legend(fl!("disk-write"), rate(rates[1]), true),
            ]));
        if let Some(activity) = activity {
            panel = panel.push(group(vec![
                pair(fl!("fact-disk-active"), percent(activity.active)),
                pair(
                    fl!("fact-disk-response"),
                    fl!(
                        "response-ms",
                        value = format!("{:.1}", activity.response_ms)
                    ),
                ),
            ]));
        }

        let mut list = widget::column::with_capacity(6).spacing(spacing.space_xxxs);
        if let Some(kind) = disk.and_then(|disk| disk_kind(disk.kind)) {
            list = list.push(line(fl!("fact-disk-type"), kind));
        }
        if let Some(bytes) = disk.map(|disk| disk.size).filter(|size| *size > 0) {
            list = list.push(line(fl!("fact-disk-capacity"), size(bytes)));
        }
        if let Some(facts) = facts {
            if let Some(bytes) = facts.formatted {
                list = list.push(line(fl!("fact-disk-formatted"), size(bytes)));
            }
            list = list
                .push(line(fl!("fact-disk-system"), yes_no(facts.system)))
                .push(line(fl!("fact-disk-swap"), yes_no(facts.swap)));
        }
        panel = panel.push(list);

        // Mount points under their key, one per line and free to wrap: a removable drive is
        // mounted under a path with the user's and the volume's names in it.
        if let Some(facts) = facts.filter(|facts| !facts.mounts.is_empty()) {
            let mut mounts = widget::column::with_capacity(facts.mounts.len() + 1)
                .push(widget::text::caption(fl!("fact-disk-mounts")).wrapping(Wrapping::None));
            for point in &facts.mounts {
                mounts = mounts.push(widget::text::caption(point.clone()));
            }
            panel = panel.push(mounts);
        }
        panel.into()
    }

    /// The interface to ask NetworkManager about: the card on screen, when it is wireless.
    #[must_use]
    pub fn wireless(&self) -> Option<String> {
        let Device::Network(_) = self.device else {
            return None;
        };
        let node = self.node(self.device);
        self.catalog
            .interface(node)
            .is_some_and(|card| card.kind == LinkKind::Wireless)
            .then(|| node.to_owned())
    }

    /// What NetworkManager answered for `iface`; `None` clears what was shown.
    pub fn set_wifi(&mut self, iface: String, info: Option<WifiInfo>) {
        self.wifi = info.map(|info| (iface.into_boxed_str(), info));
    }

    /// The facts column of a network card.
    ///
    /// Two groups of pairs: the rates now, each with a stretch of the line it is drawn in -
    /// the graph's legend, as the reference puts it - then the totals since the card came up,
    /// and the signal of a wireless one. Under them a list of what the card is, and its
    /// addresses, each under its key on lines of their own: an IPv6 address does not fit
    /// beside a key in this width. Every line is drawn only when its source answered.
    fn net_panel(&self, i: usize) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let device = Device::Network(i);
        let node = self.node(device);
        let facts = self
            .net_facts
            .as_ref()
            .filter(|(at, _)| **at == *node)
            .map(|(_, facts)| facts);
        let wifi = self
            .wifi
            .as_ref()
            .filter(|(at, _)| **at == *node)
            .map(|(_, info)| info);
        let card = self.catalog.interface(node);
        let rates = self
            .probe
            .nets()
            .get(i)
            .map_or([0.0; 2], |meter| meter.rate);
        let color = self.colors.bands[Kind::Network.bands()[0] as usize].unwrap_or(Color::WHITE);

        let pair = |label: String, value: String| {
            widget::column::with_capacity(2)
                .push(widget::text::caption(label).wrapping(Wrapping::None))
                .push(widget::text::heading(value).wrapping(Wrapping::None))
                .apply(Element::from)
        };
        let legend = |label: String, value: String, dashed: bool| {
            legend_pair(
                label,
                value,
                LineSample { color, dashed },
                spacing.space_xxs,
            )
        };
        // A narrower key than the other pages: a MAC, a packet count or a link speed is wider
        // than what is left beside `FACT_KEY_WIDTH`, and is wrapped rather than cut if it still
        // does not fit.
        let line = |label: String, value: String| {
            widget::row::with_capacity(2)
                .push(
                    widget::text::caption(label)
                        .wrapping(Wrapping::None)
                        .width(Length::Fixed(DEVICE_KEY_WIDTH)),
                )
                .push(widget::text::caption(value).wrapping(Wrapping::WordOrGlyph))
        };
        let both = |(rx, tx): (u64, u64)| fl!("net-pair", rx = rx.to_string(), tx = tx.to_string());

        let mut panel = widget::column::with_capacity(6)
            .spacing(spacing.space_xxs)
            .push(group(vec![
                legend(fl!("net-receive"), rate(rates[0]), false),
                legend(fl!("net-send"), rate(rates[1]), true),
            ]));
        if let Some((rx, tx)) = facts.and_then(|facts| facts.bytes) {
            panel = panel.push(group(vec![
                pair(fl!("net-received"), size(rx)),
                pair(fl!("net-sent"), size(tx)),
            ]));
        }
        if let Some(wifi) = wifi {
            panel = panel.push(group(vec![pair(
                fl!("net-signal"),
                percent(f32::from(wifi.strength) / 100.0),
            )]));
        }

        let mut list = widget::column::with_capacity(14).spacing(spacing.space_xxxs);
        let down = facts.is_some_and(|facts| facts.down);
        if down {
            list = list.push(line(fl!("fact-net-state"), fl!("fact-net-disconnected")));
        }
        if let Some(card) = card {
            list = list.push(line(
                fl!("fact-net-type"),
                match card.kind {
                    LinkKind::Wireless => fl!("device-net-wireless"),
                    _ => fl!("device-net-ethernet"),
                },
            ));
        }
        if let Some(wifi) = wifi {
            list = list.push(line(fl!("fact-net-ssid"), wifi.ssid.clone()));
            if let Some(band) = wifi.band {
                let ghz = match band {
                    WifiBand::TwoFour => "2.4",
                    WifiBand::Five => "5",
                    WifiBand::Six => "6",
                };
                list = list.push(line(fl!("fact-net-band"), fl!("net-band", value = ghz)));
            }
        }
        let speed = match wifi {
            Some(wifi) => wifi.bitrate_mbps,
            None => facts.and_then(|facts| facts.speed_mbps),
        };
        if let Some(speed) = speed.filter(|_| !down) {
            list = list.push(line(fl!("fact-net-speed"), link_speed(speed)));
        }
        let duplex = facts
            .and_then(|facts| facts.duplex)
            .filter(|_| wifi.is_none() && !down);
        if let Some(duplex) = duplex {
            list = list.push(line(
                fl!("fact-net-duplex"),
                match duplex {
                    Duplex::Full => fl!("net-duplex-full"),
                    Duplex::Half => fl!("net-duplex-half"),
                },
            ));
        }
        if let Some(facts) = facts {
            if let Some(mac) = &facts.mac {
                list = list.push(line(fl!("fact-net-mac"), mac.clone()));
            }
            if let Some(mtu) = facts.mtu {
                list = list.push(line(fl!("fact-net-mtu"), mtu.to_string()));
            }
            if let Some(driver) = &facts.driver {
                list = list.push(line(fl!("fact-net-driver"), driver.clone()));
            }
        }
        list = list.push(line(fl!("fact-net-interface"), node.to_owned()));
        if let Some(facts) = facts {
            for (label, counts) in [
                (fl!("fact-net-packets"), facts.packets),
                (fl!("fact-net-errors"), facts.errors),
                (fl!("fact-net-dropped"), facts.dropped),
            ] {
                if let Some(counts) = counts {
                    list = list.push(line(label, both(counts)));
                }
            }
        }
        panel = panel.push(list);

        // Addresses under their keys, one per line, free to wrap: the longest IPv6 address is
        // wider than the column beside a key.
        if let Some(facts) = facts.filter(|facts| !facts.down) {
            let block = |key: String, values: Vec<String>| -> Option<Element<'_, Message>> {
                if values.is_empty() {
                    return None;
                }
                let mut lines = widget::column::with_capacity(values.len() + 1)
                    .push(widget::text::caption(key).wrapping(Wrapping::None));
                for value in values {
                    lines = lines.push(widget::text::caption(value));
                }
                Some(lines.into())
            };
            let blocks = [
                block(
                    fl!("fact-net-ipv4"),
                    facts
                        .ipv4
                        .iter()
                        .map(|(ip, prefix)| format!("{ip}/{prefix}"))
                        .collect(),
                ),
                block(
                    fl!("fact-net-ipv6"),
                    facts
                        .ipv6
                        .iter()
                        .map(|(ip, prefix)| format!("{ip}/{prefix}"))
                        .collect(),
                ),
                block(
                    fl!("fact-net-gateway"),
                    facts
                        .gateway4
                        .map(|ip| ip.to_string())
                        .into_iter()
                        .chain(facts.gateway6.map(|ip| ip.to_string()))
                        .collect(),
                ),
            ];
            let mut addresses = widget::column::with_capacity(3).spacing(spacing.space_xxxs);
            for block in blocks.into_iter().flatten() {
                addresses = addresses.push(block);
            }
            panel = panel.push(addresses);
        }
        panel.into()
    }

    /// What a process asked of the graphics cards over the last tick.
    #[must_use]
    pub fn gpu_usage(&self, pid: u32) -> crate::gpu::GpuUse {
        self.gpus.usage(pid)
    }

    /// The busiest graphics card's utilization, for the process list's heading.
    #[must_use]
    pub fn gpu_busiest(&self) -> Option<f32> {
        self.gpus.busiest()
    }

    /// The last sample, for whoever needs the machine-wide figures.
    #[must_use]
    pub fn last(&self) -> &Sample {
        &self.last
    }

    /// What the graph offers on a right click: the two views, the current one ticked.
    fn graph_menu(&self) -> Vec<widget::menu::Tree<Message>> {
        widget::menu::items(
            &HashMap::new(),
            vec![
                widget::menu::Item::CheckBox(
                    fl!("show-per-core"),
                    None,
                    self.per_core,
                    Action::PerCore,
                ),
                widget::menu::Item::CheckBox(
                    fl!("show-overall"),
                    None,
                    !self.per_core,
                    Action::Overall,
                ),
            ],
        )
    }

    /// What the machine is doing, and under it what the machine is.
    ///
    /// The top group is a grid rather than a stack: the reference fits six figures into the
    /// height a single column spends on four, and the pairing carries meaning of its own -
    /// how busy against how fast, and the three counts of things the kernel is holding open.
    fn facts_panel(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let busy = cpu_busy(&self.last.cpu);
        let iowait = self.last.cpu[3];
        let (processes, threads) = self.counts;
        let color = self.colors.bands[Kind::Cpu.bands()[0] as usize].unwrap_or(Color::WHITE);

        // A step between the label and its figure. The reference makes the figure larger;
        // the stack has one interface size and four sizes reserved for headings, so the step
        // here is weight - a deliberate divergence from the reference.
        let pair = |label: String, value: String| {
            widget::column::with_capacity(2)
                .push(widget::text::caption(label).wrapping(Wrapping::None))
                .push(widget::text::heading(value).wrapping(Wrapping::None))
                .apply(Element::from)
        };
        let line = |label: String, value: String| {
            widget::row::with_capacity(2)
                .push(
                    widget::text::caption(label)
                        .wrapping(Wrapping::None)
                        .width(Length::Fixed(FACT_KEY_WIDTH)),
                )
                .push(widget::text::caption(value).wrapping(Wrapping::None))
        };

        // The load and the wait for I/O carry a stretch of their line: the graph draws both,
        // the load solid and the wait dashed, the way a network card's two directions are.
        let legend = |label: String, value: String, dashed: bool| {
            legend_pair(
                label,
                value,
                LineSample { color, dashed },
                spacing.space_xxs,
            )
        };
        let mut top = vec![legend(fl!("fact-utilization"), percent(busy), false)];
        if let Some(khz) = self.speed_khz {
            top.push(pair(fl!("fact-speed"), gigahertz(khz)));
        }
        let mut counts = vec![
            pair(fl!("fact-processes"), processes.to_string()),
            pair(fl!("fact-threads"), threads.to_string()),
        ];
        if let Some(handles) = self.handles {
            counts.push(pair(fl!("fact-handles"), handles.to_string()));
        }

        let mut panel = widget::column::with_capacity(16)
            .spacing(spacing.space_xxs)
            .push(group(top));
        // A row of their own: a third figure beside load and clock does not fit the column.
        let mut second = vec![legend(fl!("fact-iowait"), percent(iowait), true)];
        if let Some(celsius) = self.cpu_temperature {
            second.push(pair(
                fl!("fact-temperature"),
                fl!("temperature-c", value = format!("{celsius:.0}")),
            ));
        }
        panel = panel.push(group(second));
        let panel = panel
            .push(group(counts))
            .push(group(vec![pair(fl!("fact-uptime"), uptime())]));

        // The list is tighter than the group above it: these are rows of a table, not
        // figures, and the reference pitches them at twenty pixels against the group's fifty.
        let mut list = widget::column::with_capacity(11).spacing(spacing.space_xxxs);
        if let Some(khz) = self.facts.base_khz {
            list = list.push(line(fl!("fact-base-speed"), gigahertz(khz)));
        }
        list = list
            .push(line(fl!("fact-sockets"), self.facts.sockets.to_string()))
            .push(line(fl!("fact-cpus"), self.facts.cpus.to_string()));
        if !self.facts.virtualization.is_empty() {
            list = list.push(line(
                fl!("fact-virtualization"),
                self.facts.virtualization.clone(),
            ));
        }
        list = list.push(line(
            fl!("fact-virtual"),
            if self.facts.virtualized {
                fl!("fact-yes")
            } else {
                fl!("fact-no")
            },
        ));
        for (level, size_bytes) in &self.facts.caches {
            list = list.push(line(
                fl!("fact-cache", level = level.clone()),
                size(*size_bytes),
            ));
        }
        if !self.facts.cpufreq_driver.is_empty() {
            list = list.push(line(
                fl!("fact-cpufreq-driver"),
                self.facts.cpufreq_driver.clone(),
            ));
        }
        if !self.facts.cpufreq_governor.is_empty() {
            list = list.push(line(
                fl!("fact-cpufreq-governor"),
                self.facts.cpufreq_governor.clone(),
            ));
        }

        panel.push(list).into()
    }

    /// One plot per logical processor, laid out in a grid.
    ///
    /// Wrapped in `responsive` for the same reason a single plot is: the tiles are drawn by a
    /// fixed-size widget, and how wide each one may be is only known once the page around it
    /// has been laid out.
    fn core_tiles(&self, gap: u16) -> Element<'_, Message> {
        let count = self.cores.len();
        let columns = tile_columns(count);
        let lines = count.div_ceil(columns);

        widget::responsive(move |size| {
            let gaps = gap as f32 * (columns.saturating_sub(1)) as f32;
            let width = ((size.width - gaps) / columns as f32).max(1.0);
            let mut tile = (width * TILE_ASPECT).max(TILE_MIN_HEIGHT);

            // The shape gives way before the page does: a machine with many cores would
            // otherwise push the grid off the bottom of the window.
            let rows_gaps = gap as f32 * (lines.saturating_sub(1)) as f32;
            let room = (size.height - rows_gaps) / lines as f32;
            if room > 1.0 && room < tile {
                tile = room.max(1.0);
            }

            // Fill on both, because the children are FillPortion: a Shrink row resolves them
            // against their intrinsic width, and the first tile takes the row while the rest
            // lay out at zero.
            let mut grid = widget::column::with_capacity(lines)
                .spacing(gap)
                .width(Length::Fill);
            for line in 0..lines {
                let mut row = widget::row::with_capacity(columns)
                    .spacing(gap)
                    .width(Length::Fill);
                for slot in 0..columns {
                    let i = line * columns + slot;
                    row = match self.cores.get(i) {
                        Some(set) => row.push(
                            widget::container(self.plot(
                                Kind::Cpu,
                                set,
                                1 + self.devices.len() + i,
                                tile,
                                graph_style(Kind::Cpu, GRID_COLS, GRID_ROWS),
                                None,
                            ))
                            .width(Length::FillPortion(1)),
                        ),
                        // The last row is padded rather than stretched, so a machine with six
                        // cores does not draw two double-width tiles.
                        None => row.push(widget::Space::new().width(Length::FillPortion(1))),
                    };
                }
                grid = grid.push(row);
            }
            grid.into()
        })
        .into()
    }

    /// The history a row draws. Falls back to the machine-wide set rather than panicking on
    /// a number the last tick invalidated - the next tick puts the selection right.
    fn rings_of(&self, device: Device) -> &Rings {
        match device {
            Device::Disk(i) => self.disks.get(i),
            Device::Network(i) => self.nets.get(i),
            Device::Gpu(i) => self.gpu_history.get(i).map(|history| &history.busy),
            _ => None,
        }
        .unwrap_or(&self.history)
    }

    /// The kernel's name for a device, which is the key to everything else about it.
    fn node(&self, device: Device) -> &str {
        match device {
            Device::Disk(i) => self.probe.disks().get(i).map(|meter| &*meter.name),
            Device::Network(i) => self.probe.nets().get(i).map(|meter| &*meter.name),
            Device::Gpu(i) => self.gpus.cards().get(i).map(|card| &*card.node),
            _ => None,
        }
        .unwrap_or("")
    }

    /// What `pci.ids` calls a graphics card, if it knows the card.
    fn gpu_name(&self, device: Device) -> Option<&GpuName> {
        match device {
            Device::Gpu(i) => self.gpu_names.get(i)?.as_ref(),
            _ => None,
        }
    }

    /// The card's product name, `NVIDIA GeForce GTX 1660`, or nothing for a card the table
    /// does not know.
    fn gpu_model(&self, device: Device) -> Option<String> {
        self.gpu_name(device)
            .map(|name| name.model.clone())
            .filter(|model| !model.is_empty())
    }

    /// The top line of a rail row, and the heading of the page.
    ///
    /// A drive is called by its model, the way the reference calls it: a name off the box the
    /// user bought. A network card has no such name short enough for a rail row - `pci.ids`
    /// spells it out in fifty characters - so it goes by what it is, and the full name sits
    /// beside the heading where there is room for it. A graphics card goes by what it is, as
    /// the processor does and as the reference calls it: `pci.ids` names an older card in
    /// seventy characters, and two cards are told apart by their node.
    fn title(&self, device: Device) -> String {
        match device {
            Device::Cpu => fl!("device-cpu"),
            Device::Memory => fl!("device-memory"),
            Device::Disk(_) => {
                let node = self.node(device);
                self.catalog
                    .disk(node)
                    .map(|disk| disk.model.clone())
                    .filter(|model| !model.is_empty())
                    .unwrap_or_else(|| node.to_owned())
            }
            // The shortened name, which is the model without the words every card in the
            // table shares. A card the table does not name, or names in shared words only,
            // goes by its link type - which is what the reference calls it anyway.
            Device::Network(_) => {
                let card = self.catalog.interface(self.node(device));
                match card
                    .map(|card| card.short.as_str())
                    .filter(|s| !s.is_empty())
                {
                    Some(short) => short.to_owned(),
                    None if card.is_some_and(|card| card.kind == LinkKind::Wireless) => {
                        fl!("device-net-wireless")
                    }
                    None => fl!("device-net-ethernet"),
                }
            }
            Device::Gpu(_) => fl!("device-gpu"),
        }
    }

    /// The heading of the page: the rail's name, except for a network card and a disk, which
    /// are headed by what they are - `Ethernet`, `Wi-Fi`, `Диск (nvme0n1)` - as the reference
    /// heads them, with the full name beside. A model is long enough to leave the rest no room
    /// beside it once the facts column takes its share of the width.
    fn heading_title(&self, device: Device) -> String {
        match device {
            // `Диск (nvme0n1)`: a drive's model is as long as a card's, and goes beside.
            Device::Disk(_) => fl!(
                "device-node",
                what = fl!("device-disk"),
                node = self.node(device)
            ),
            Device::Network(_) => match self.catalog.interface(self.node(device)) {
                Some(card) if card.kind == LinkKind::Wireless => fl!("device-net-wireless"),
                _ => fl!("device-net-ethernet"),
            },
            _ => self.title(device),
        }
    }

    /// The rail's names, cut to the width a row has and told apart where two came out alike.
    ///
    /// Two cards of one model, or two drives of one part number, would otherwise carry the
    /// same name twice and be distinguishable only by the line beneath. Names are built for
    /// the whole rail at once because that comparison needs all of them.
    fn titles(&self) -> Vec<String> {
        let base: Vec<String> = self.devices.iter().map(|d| self.title(*d)).collect();
        self.devices
            .iter()
            .enumerate()
            .map(|(i, device)| {
                let twin = self.devices.iter().enumerate().any(|(j, other)| {
                    j != i && other.kind() == device.kind() && base[j] == base[i]
                });
                let node = self.node(*device);
                if twin && !node.is_empty() {
                    // The node is what makes them two, so it is what the name has to keep.
                    let room = TITLE_CHARS.saturating_sub(node.chars().count() + 3);
                    fl!("device-node", what = elide(&base[i], room), node = node)
                } else {
                    elide(&base[i], TITLE_CHARS)
                }
            })
            .collect()
    }

    /// What sits against the right edge of the heading: the identity that did not fit in the
    /// rail. Empty for a device that has nothing more to say.
    fn aside(&self, device: Device) -> String {
        match device {
            Device::Cpu => self.facts.model.clone(),
            Device::Memory => String::new(),
            // The model and the size; the node is in the heading.
            Device::Disk(_) => {
                let Some(disk) = self.catalog.disk(self.node(device)) else {
                    return String::new();
                };
                match (disk.model.is_empty(), disk.size > 0) {
                    (false, true) => fl!(
                        "device-disk-aside",
                        model = disk.model.clone(),
                        size = size(disk.size)
                    ),
                    (false, false) => disk.model.clone(),
                    (true, true) => size(disk.size),
                    (true, false) => String::new(),
                }
            }
            Device::Network(_) => self
                .catalog
                .interface(self.node(device))
                .map(|card| card.model.clone())
                .unwrap_or_default(),
            Device::Gpu(_) => self.gpu_model(device).unwrap_or_default(),
        }
    }

    /// The middle line of a rail row: what the device is.
    fn detail(&self, device: Device) -> String {
        let s = &self.last;
        match device {
            Device::Cpu => self.facts.model.clone(),
            Device::Memory => fl!(
                "summary-memory",
                used = size(s.mem[0]),
                total = size(s.mem_total)
            ),
            // Everything the machine did not publish is left out rather than written as a
            // blank: a drive with no model reads as its node and its size, and a card with
            // no negotiated speed as its node alone.
            Device::Disk(_) => {
                let node = self.node(device);
                let mut what = Vec::with_capacity(2);
                if let Some(disk) = self.catalog.disk(node) {
                    if let Some(kind) = disk_kind(disk.kind) {
                        what.push(kind);
                    }
                    if disk.size > 0 {
                        what.push(size(disk.size));
                    }
                }
                match what.is_empty() {
                    true => node.to_owned(),
                    false => fl!("device-node", what = what.join(", "), node = node),
                }
            }
            Device::Network(_) => {
                let node = self.node(device);
                match self
                    .catalog
                    .interface(node)
                    .and_then(|card| card.speed_mbps)
                    .map(link_speed)
                {
                    Some(speed) => fl!("device-node", what = speed, node = node),
                    None => node.to_owned(),
                }
            }
            // The product, `NVIDIA GeForce GTX 1660`; the node for a card the table does not
            // know, so the line is never blank.
            Device::Gpu(_) => self
                .gpu_model(device)
                .unwrap_or_else(|| self.node(device).to_owned()),
        }
    }

    /// The bottom line of a rail row: what it is doing right now.
    ///
    /// Both rates on one line, as the reference puts them - it writes `S: 0 R: 0 Kbps` in the
    /// width one figure would take spelled out.
    fn reading(&self, device: Device) -> String {
        let s = &self.last;
        match device {
            Device::Cpu => with_temperature(percent(cpu_busy(&s.cpu)), self.cpu_temperature),
            Device::Memory => percent(s.mem[0] as f32 / s.mem_total.max(1) as f32),
            Device::Disk(i) => {
                let meter = self.probe.disks().get(i);
                let lanes = meter.map_or([0.0; 2], |meter| meter.rate);
                fl!(
                    "summary-disk-rate",
                    read = rate(lanes[0]),
                    write = rate(lanes[1])
                )
            }
            Device::Network(i) => {
                let meter = self.probe.nets().get(i);
                let lanes = meter.map_or([0.0; 2], |meter| meter.rate);
                fl!("summary-net-rate", rx = rate(lanes[0]), tx = rate(lanes[1]))
            }
            Device::Gpu(i) => {
                let card = self.gpus.cards().get(i);
                with_temperature(gpu_busy(card), card.and_then(|card| card.temperature))
            }
        }
    }
}

/// Where an engine class goes among a card's engines: the reference's order, 3D first.
///
/// `xe` names its classes after the hardware - `rcs`, `ccs`, `bcs`, `vcs`, `vecs` - and they
/// are the render, compute, copy, video and video-enhance engines `i915` names in words.
fn engine_rank(class: &str) -> (u8, &str) {
    let rank = match class {
        "render" | "gfx" | "rcs" => 0,
        "compute" | "ccs" => 1,
        "copy" | "dma" | "bcs" => 2,
        "video" | "vcs" => 3,
        "video-enhance" | "vpe" | "vecs" => 4,
        "dec" => 5,
        "enc" => 6,
        "enc_1" => 7,
        "jpeg" => 8,
        _ => 9,
    };
    (rank, class)
}

/// What to call an engine class. A class this does not know goes by the driver's name.
fn engine_label(class: &str) -> String {
    match class {
        "render" | "gfx" | "rcs" => fl!("engine-3d"),
        "compute" | "ccs" => fl!("engine-compute"),
        "copy" | "dma" | "bcs" => fl!("engine-copy"),
        "video" | "vcs" => fl!("engine-video"),
        "video-enhance" | "vpe" | "vecs" => fl!("engine-video-enhance"),
        "dec" => fl!("engine-decode"),
        "enc" => fl!("engine-encode"),
        "enc_1" => fl!("engine-encode-2"),
        "jpeg" => fl!("engine-jpeg"),
        other => other.to_owned(),
    }
}

/// A rail reading with its temperature beside it, `16% (34 °C)`, as the reference writes it
/// for a graphics card; the reading alone where there is no sensor.
fn with_temperature(reading: String, celsius: Option<f32>) -> String {
    match celsius {
        Some(celsius) => fl!(
            "summary-temperature",
            reading = reading,
            temp = format!("{celsius:.0}")
        ),
        None => reading,
    }
}

/// How busy a card is, or the dash for a card whose driver does not say.
fn gpu_busy(card: Option<&Card>) -> String {
    card.and_then(|card| card.busy)
        .map_or_else(|| fl!("no-value"), percent)
}

/// One figure of a graphics card's facts column.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GpuFact {
    Utilization,
    Temperature,
    MemoryController,
    VideoMemory,
    SharedMemory,
}

/// The figures a card's facts column draws, in this order: utilization always, every other
/// one only where its source answered.
fn gpu_facts(card: &Card) -> Vec<GpuFact> {
    let mut facts = vec![GpuFact::Utilization];
    if card.temperature.is_some() {
        facts.push(GpuFact::Temperature);
    }
    if card.memory_busy.is_some() {
        facts.push(GpuFact::MemoryController);
    }
    if card.memory.is_some() {
        facts.push(GpuFact::VideoMemory);
    }
    if card.shared.is_some() {
        facts.push(GpuFact::SharedMemory);
    }
    facts
}

/// Figures per row of the facts column. Three do not fit in `FACTS_WIDTH`: `Контролер памʼяті`
/// alone takes about a hundred pixels.
const GPU_FACTS_PER_ROW: usize = 2;

/// The facts panel of a graphics card: what it is doing, what memory it holds, then what it
/// is.
///
/// Utilization is always drawn - a dash for a card that publishes none, so the page says
/// "unknown" in the place the figure would be. Every other figure is drawn only when its
/// source answered: temperature where the card has a sensor of its own, the memory controller
/// and video memory for NVIDIA and AMD, shared memory for AMD (against its limit) and Intel
/// (alone, as it has none). They go two to a row, in `gpu_facts` order. The chip is drawn only
/// when `pci.ids` names one.
fn gpu_panel<'a>(card: &'a Card, name: Option<&GpuName>) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let pair = |label: String, value: String| {
        widget::column::with_capacity(2)
            .push(widget::text::caption(label).wrapping(Wrapping::None))
            .push(widget::text::heading(value).wrapping(Wrapping::None))
            .apply(Element::from)
    };
    let line = |label: String, value: String| {
        widget::row::with_capacity(2)
            .push(
                widget::text::caption(label)
                    .wrapping(Wrapping::None)
                    .width(Length::Fixed(DEVICE_KEY_WIDTH)),
            )
            .push(widget::text::caption(value).wrapping(Wrapping::WordOrGlyph))
    };

    let of = |used: u64, total: u64| {
        fl!(
            "fact-mem-committed-value",
            used = size(used),
            limit = size(total)
        )
    };
    // Every arm but the first only runs for a fact `gpu_facts` found a reading for.
    let figure = |fact: GpuFact| match fact {
        GpuFact::Utilization => pair(fl!("fact-utilization"), gpu_busy(Some(card))),
        GpuFact::Temperature => pair(
            fl!("fact-temperature"),
            card.temperature.map_or_else(
                || fl!("no-value"),
                |celsius| fl!("temperature-c", value = format!("{celsius:.0}")),
            ),
        ),
        GpuFact::MemoryController => pair(
            fl!("fact-gpu-memory-busy"),
            card.memory_busy.map_or_else(|| fl!("no-value"), percent),
        ),
        GpuFact::VideoMemory => pair(
            fl!("fact-gpu-memory"),
            card.memory
                .map_or_else(|| fl!("no-value"), |(used, total)| of(used, total)),
        ),
        GpuFact::SharedMemory => pair(
            fl!("fact-gpu-shared"),
            card.shared.map_or_else(
                || fl!("no-value"),
                |(used, limit)| match limit {
                    Some(limit) => of(used, limit),
                    None => size(used),
                },
            ),
        ),
    };

    let mut list = widget::column::with_capacity(8).spacing(spacing.space_xxxs);
    let (core, memory) = card.clocks;
    if let Some(mhz) = core {
        list = list.push(line(
            fl!("fact-gpu-core-clock"),
            fl!("clock-mhz", value = mhz),
        ));
    }
    if let Some(mhz) = memory {
        list = list.push(line(
            fl!("fact-gpu-memory-clock"),
            fl!("clock-mhz", value = mhz),
        ));
    }
    if let Some((used, limit)) = card.power {
        let watts = |w: f32| fl!("power-w", value = format!("{w:.0}"));
        let value = match limit {
            Some(limit) => fl!(
                "fact-mem-committed-value",
                used = watts(used),
                limit = watts(limit)
            ),
            None => watts(used),
        };
        list = list.push(line(fl!("fact-gpu-power"), value));
    }
    if let Some(fan) = card.fan {
        let value = match fan {
            Fan::Percent(share) => percent(share as f32 / 100.0),
            Fan::Rpm(rpm) => fl!("fan-rpm", value = rpm),
        };
        list = list.push(line(fl!("fact-gpu-fan"), value));
    }
    if let Some(chip) = name
        .map(|name| name.chip.as_str())
        .filter(|c| !c.is_empty())
    {
        list = list.push(line(fl!("fact-gpu-chip"), chip.to_owned()));
    }
    if !card.driver.is_empty() {
        list = list.push(line(fl!("fact-gpu-driver"), card.driver.to_string()));
    }
    list = list
        .push(line(fl!("fact-gpu-node"), card.node.to_string()))
        .push(line(fl!("fact-gpu-location"), card.address.to_string()));

    let facts = gpu_facts(card);
    let mut panel = widget::column::with_capacity(4).spacing(spacing.space_xxs);
    for row in facts.chunks(GPU_FACTS_PER_ROW) {
        panel = panel.push(group(row.iter().map(|fact| figure(*fact)).collect()));
    }
    panel.push(list).into()
}

/// The processor's load as the window draws and prints it: user, nice and system. The wait
/// for I/O is idle time - the processor is free while a disk answers - and is not load.
#[must_use]
pub fn cpu_busy(bands: &[f32; 4]) -> f32 {
    bands[0] + bands[1] + bands[2]
}

/// What a processor ring holds: the load as the first band and the wait for I/O as the
/// second, under [`Style::Lines`] a solid curve and a dashed line. The last two bands stay
/// empty, and [`graph_lines`] leaves them out of the graph.
fn cpu_lines(bands: &[f32; 4]) -> [f32; 4] {
    [cpu_busy(bands), bands[3], 0.0, 0.0]
}

/// How many of a kind's bands its graph draws under [`Style::Lines`]: the processor's two of
/// [`cpu_lines`], every band of anything else.
fn graph_lines(kind: Kind) -> usize {
    match kind {
        Kind::Cpu => 2,
        _ => kind.bands().len(),
    }
}

/// The style a device's graph is drawn in: a network card's and a disk's two directions as
/// lines of their own - receive and read solid, send and write dashed - and the processor's
/// load solid with its wait for I/O dashed ([`cpu_lines`]); everything else as one curve.
fn graph_style(kind: Kind, cols: u16, rows: u16) -> Style {
    if matches!(kind, Kind::Network | Kind::Disk | Kind::Cpu) {
        Style::Lines { cols, rows }
    } else {
        Style::Curve { cols, rows }
    }
}

/// The stretch of line beside a rate in the network facts: what that rate looks like on the
/// graph.
const LEGEND_WIDTH: f32 = 16.0;
const LEGEND_HEIGHT: f32 = 8.0;

/// A figure of the facts column with a stretch of its graph line before the label: the
/// graph's legend, as the reference puts it beside a network card's and a disk's rates.
fn legend_pair<'a>(
    label: String,
    value: String,
    sample: LineSample,
    gap: u16,
) -> Element<'a, Message> {
    widget::column::with_capacity(2)
        .push(
            widget::row::with_capacity(2)
                .spacing(gap)
                .align_y(Alignment::Center)
                .push(
                    widget::canvas(sample)
                        .width(Length::Fixed(LEGEND_WIDTH))
                        .height(Length::Fixed(LEGEND_HEIGHT)),
                )
                .push(widget::text::caption(label).wrapping(Wrapping::None)),
        )
        .push(widget::text::heading(value).wrapping(Wrapping::None))
        .into()
}

/// A stretch of a graph line, solid or dashed, in the device's colour.
struct LineSample {
    color: Color,
    dashed: bool,
}

impl canvas::Program<Message, cosmic::Theme, cosmic::Renderer> for LineSample {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &cosmic::Renderer,
        _theme: &cosmic::Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry<cosmic::Renderer>> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        // Half a pixel down, so the 1px stroke lands on a row and not across two.
        let y = (bounds.height / 2.0).round() + 0.5;
        let path = canvas::Path::line(Point::new(0.0, y), Point::new(bounds.width, y));
        let mut stroke = canvas::Stroke::default()
            .with_color(self.color)
            .with_width(1.0);
        if self.dashed {
            stroke.line_dash = canvas::LineDash {
                segments: &LINE_DASH,
                offset: 0,
            };
        }
        frame.stroke(&path, stroke);
        vec![frame.into_geometry()]
    }
}

/// What to call a drive of this kind, or nothing when the machine would not say.
fn disk_kind(kind: DiskKind) -> Option<String> {
    match kind {
        DiskKind::Nvme => Some(fl!("device-disk-nvme")),
        DiskKind::Ssd => Some(fl!("device-disk-ssd")),
        DiskKind::Hdd => Some(fl!("device-disk-hdd")),
        DiskKind::Removable => Some(fl!("device-disk-removable")),
        DiskKind::Unknown => None,
    }
}

/// A negotiated link speed, in the unit it is usually spoken in: gigabits once it reaches a
/// thousand megabits, which is where every wired card of the last twenty years sits.
fn link_speed(mbps: u32) -> String {
    let gbit: u32 = mbps / 1000;
    if mbps >= 1000 && mbps.is_multiple_of(1000) {
        fl!("link-gbit", value = gbit)
    } else {
        fl!("link-mbit", value = mbps)
    }
}

/// A selected rail row: the grey of a selected list item, and neutral text with it.
///
/// `Button::ListItem` tints text and icon with the accent when selected. The stack's lists
/// never tint a selected row with the accent, and neither reference does it - the
/// selected row of the reference's rail is the same white as every other row. Every state maps
/// to the one appearance, so hovering the current device does not flicker it back to the
/// unselected look. Same shape as `sidebar::selected_style` in wmde-files, at radius 0 rather
/// than 2: the file manager's rounding is one of the two exceptions the lists chapter records,
/// and this is not a third.
fn selected_row() -> cosmic::theme::Button {
    fn appearance(theme: &cosmic::Theme) -> widget::button::Style {
        let cosmic = theme.cosmic();
        let mut style = widget::button::Style::new();
        style.background =
            Some(Color::from(cosmic.primary(theme.transparent).component.hover).into());
        style.text_color = Some(Color::from(cosmic.on_bg_color()));
        style.icon_color = Some(Color::from(cosmic.on_bg_color()));
        style.border_radius = [0.0_f32; 4].into();
        style
    }
    cosmic::theme::Button::Custom {
        active: Box::new(|_focused, theme| appearance(theme)),
        disabled: Box::new(appearance),
        hovered: Box::new(|_focused, theme| appearance(theme)),
        pressed: Box::new(|_focused, theme| appearance(theme)),
    }
}

/// One row of the facts panel's top group.
///
/// A free function and not a closure inside `facts_panel`: a closure taking an `Element` and
/// returning a `Row` ties the two lifetimes together through the closure's own signature, and
/// the borrow checker then refuses to let the row outlive the call.
fn group<'a>(cells: Vec<Element<'a, Message>>) -> widget::Row<'a, Message, cosmic::Theme> {
    let spacing = cosmic::theme::spacing();
    let mut row = widget::row::with_capacity(cells.len()).spacing(spacing.space_s);
    for cell in cells {
        row = row.push(cell);
    }
    row
}

fn last_seconds() -> String {
    let count = WINDOW as i64;
    fl!("last-seconds", count = count)
}

/// A share of the whole, as the reference writes it: whole per cent, no decimal.
fn percent(share: f32) -> String {
    format!("{:.0}%", share * 100.0)
}

fn gigahertz(khz: u64) -> String {
    fl!(
        "speed-ghz",
        value = format!("{:.2}", khz as f64 / 1_000_000.0)
    )
}

/// How long the machine has been up, as the reference writes it: `dd:hh:mm:ss`.
///
/// The day field is padded like the others. Unpadded it changed width on the tenth day and
/// took the whole line with it.
fn uptime() -> String {
    let secs = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or(0.0) as u64;
    let (d, h, m, s) = (secs / 86400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    format!("{d:02}:{h:02}:{m:02}:{s:02}")
}

/// Bytes in the format the whole stack shares.
fn size(bytes: u64) -> String {
    cosmic::units::size(bytes)
}

fn rate(per_second: f64) -> String {
    cosmic::units::rate(per_second)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference draws four logical processors two by two, and that is the whole point of
    /// the rule: rows AND columns, not one long row.
    #[test]
    fn four_processors_make_a_two_by_two_grid() {
        assert_eq!(tile_columns(4), 2);
        assert_eq!(4_usize.div_ceil(tile_columns(4)), 2);
    }

    /// Twenty logical processors go four across and five down. The transpose is what
    /// `ceil(sqrt(n))` gave, and measuring `ref/mission-center/cpu-dark.png` ruled it out.
    #[test]
    fn the_grid_is_never_wider_than_it_is_tall() {
        for (n, cols) in [
            (1, 1),
            (2, 1),
            (4, 2),
            (6, 2),
            (9, 3),
            (12, 3),
            (16, 4),
            (20, 4),
        ] {
            assert_eq!(tile_columns(n), cols, "{n} processors");
            let rows = n.div_ceil(cols);
            assert!(
                rows >= cols,
                "{n} processors give {rows} rows of {cols} columns"
            );
        }
    }

    /// Every tile is drawn, and no row is left with a hole in the middle of it.
    #[test]
    fn the_grid_holds_every_processor() {
        for n in 1..=64_usize {
            let cols = tile_columns(n);
            assert!(cols >= 1);
            assert!(cols * n.div_ceil(cols) >= n, "{n} processors do not fit");
        }
    }

    /// A tile keeps the reference's shape rather than stretching: 187 by 223.
    #[test]
    fn a_tile_is_shaped_like_the_reference() {
        let width = 223.0_f32;
        assert!((width * TILE_ASPECT - 187.0).abs() < 0.5);
        // And the same shape the other reference draws: 149 by 124.
        assert!((149.0 * TILE_ASPECT - 124.0).abs() < 2.0);
    }

    /// Only the devices drawn against a fixed ceiling name one.
    #[test]
    fn a_scale_is_labelled_only_where_it_has_a_top() {
        assert!(Device::Cpu.scale_top().is_some());
        assert!(Device::Memory.scale_top().is_some());
        assert!(Device::Gpu(0).scale_top().is_some());
        assert!(Device::Disk(0).scale_top().is_none());
        assert!(Device::Network(3).scale_top().is_none());
    }

    /// The two machine-wide rows first, then a row per device in the probe's order, and the
    /// graphics cards last.
    #[test]
    fn the_rail_is_the_machine_then_its_devices() {
        assert_eq!(rail(0, 0, 0), [Device::Cpu, Device::Memory]);
        assert_eq!(
            rail(2, 1, 1),
            [
                Device::Cpu,
                Device::Memory,
                Device::Disk(0),
                Device::Disk(1),
                Device::Network(0),
                Device::Gpu(0),
            ]
        );
    }

    /// A device that went away does not leave the page pointing past the end of the list.
    #[test]
    fn a_selection_never_outlives_its_device() {
        assert_eq!(valid(Device::Disk(1), 2, 1, 0), Device::Disk(1));
        assert_eq!(valid(Device::Disk(1), 1, 1, 0), Device::Cpu);
        assert_eq!(valid(Device::Network(0), 1, 0, 0), Device::Cpu);
        assert_eq!(valid(Device::Gpu(0), 0, 0, 1), Device::Gpu(0));
        assert_eq!(valid(Device::Gpu(1), 0, 0, 1), Device::Cpu);
        // The two that are always there are never touched, whatever is plugged in.
        assert_eq!(valid(Device::Memory, 0, 0, 0), Device::Memory);
    }

    /// The processor's ring holds its load and its wait for I/O apart: iowait is idle time,
    /// not load, and is drawn as a dashed line of its own.
    #[test]
    fn the_wait_for_io_is_not_load() {
        let bands = [0.25, 0.125, 0.125, 0.5];
        assert_eq!(cpu_busy(&bands), 0.5);
        assert_eq!(cpu_lines(&bands), [0.5, 0.5, 0.0, 0.0]);
        assert_eq!(graph_lines(Kind::Cpu), 2);
        assert_eq!(graph_lines(Kind::Network), Kind::Network.bands().len());
        assert!(matches!(
            graph_style(Kind::Cpu, 4, 4),
            Style::Lines { cols: 4, rows: 4 }
        ));
    }

    fn names(list: &[&str]) -> Vec<Box<str>> {
        list.iter().map(|name| Box::from(*name)).collect()
    }

    /// A device plugged in or pulled out moves the ones after it; the selection goes with
    /// its device, and falls to the processor only when its own device is the one gone.
    #[test]
    fn a_selection_follows_its_device_by_name() {
        let disks = names(&["nvme0n1", "sda", "sdb"]);
        let nets = names(&["wlan0"]);
        let none: (&[Box<str>], &[&str]) = (&[], &[]);
        // sda pulled out: sdb, selected, moves up one.
        assert_eq!(
            follow_device(Device::Disk(2), (&disks, &["nvme0n1", "sdb"]), none),
            Device::Disk(1)
        );
        // sda pulled out while selected: it is not followed onto sdb.
        assert_eq!(
            follow_device(Device::Disk(1), (&disks, &["nvme0n1", "sdb"]), none),
            Device::Cpu
        );
        // A cable plugged in sorts the wired card before the wireless one on screen.
        assert_eq!(
            follow_device(Device::Network(0), none, (&nets, &["enp4s0", "wlan0"])),
            Device::Network(1)
        );
        // One card swapped for another in the same tick: same length, different card.
        assert_eq!(
            follow_device(Device::Network(0), none, (&nets, &["enp4s0"])),
            Device::Cpu
        );
        assert_eq!(follow_device(Device::Gpu(0), none, none), Device::Gpu(0));
    }

    /// Each device keeps its own history across a change of the list, and a device new to
    /// it starts empty - even when the list kept its length.
    #[test]
    fn a_history_stays_with_its_device() {
        let old = names(&["nvme0n1", "sda", "sdb"]);
        assert_eq!(
            follow(vec![1, 2, 3], &old, &["nvme0n1", "sdb"], || 0),
            [1, 3]
        );
        assert_eq!(
            follow(vec![1, 2, 3], &old, &["nvme0n1", "sda", "sdb", "sdc"], || 0),
            [1, 2, 3, 0]
        );
        assert_eq!(follow(vec![5], &names(&["enp4s0"]), &["wlan0"], || 0), [0]);
        // The first tick: nothing seen before, everything starts empty.
        assert_eq!(follow(Vec::new(), &[], &["sda"], || 0), [0]);
        assert!(same_names(&old, &["nvme0n1", "sda", "sdb"]));
        assert!(!same_names(&old, &["nvme0n1", "sda", "sdc"]));
    }

    /// The facts column fills rows of two, in a fixed order, with only what the card reports.
    #[test]
    fn a_card_reports_its_facts_two_to_a_row() {
        use GpuFact::*;
        let rows = |card: &Card| -> Vec<Vec<GpuFact>> {
            gpu_facts(card)
                .chunks(GPU_FACTS_PER_ROW)
                .map(<[GpuFact]>::to_vec)
                .collect()
        };

        let mut nvidia = Card::bare();
        nvidia.busy = Some(0.16);
        nvidia.temperature = Some(34.0);
        nvidia.memory_busy = Some(0.18);
        nvidia.memory = Some((448 << 20, 6 << 30));
        assert_eq!(
            rows(&nvidia),
            [
                vec![Utilization, Temperature],
                vec![MemoryController, VideoMemory]
            ]
        );

        let mut amd = Card::bare();
        amd.temperature = Some(45.0);
        amd.memory_busy = Some(0.1);
        amd.memory = Some((1 << 30, 8 << 30));
        amd.shared = Some((256 << 20, Some(8 << 30)));
        assert_eq!(
            rows(&amd),
            [
                vec![Utilization, Temperature],
                vec![MemoryController, VideoMemory],
                vec![SharedMemory]
            ]
        );

        let mut intel = Card::bare();
        intel.shared = Some((68 << 20, None));
        assert_eq!(rows(&intel), [vec![Utilization, SharedMemory]]);

        assert_eq!(rows(&Card::bare()), [vec![Utilization]]);
    }

    /// A hundred degrees until a reading passes it, then the hottest reading in whole tens.
    #[test]
    fn the_temperature_scale_grows_past_a_hundred() {
        assert_eq!(temperature_top([34.0]), 100.0);
        assert_eq!(temperature_top([34.0, 100.0]), 100.0);
        assert_eq!(temperature_top([34.0, 103.0, 60.0]), 110.0);
        assert_eq!(temperature_top([120.0]), 120.0);
        assert_eq!(temperature_top([]), 100.0);
    }

    /// The graph is redrawn against the scale the whole window needs, and drops back to a
    /// hundred once the hot reading has scrolled out.
    #[test]
    fn a_hot_minute_rescales_the_whole_graph() {
        let mut history = GpuHistory::new();
        history.push_temperature(50.0);
        history.push_temperature(110.0);
        assert_eq!(history.temperature_top, 110.0);
        assert_eq!(history.celsius.len(), 2);

        for _ in 0..WINDOW {
            history.push_temperature(40.0);
        }
        assert_eq!(history.celsius.len(), WINDOW);
        assert_eq!(history.temperature_top, 100.0);
    }

    /// Engines go in the reference's order whatever order the driver lists them in, and a
    /// class this does not know goes last.
    #[test]
    fn engines_go_3d_first_and_unknown_last() {
        let mut classes = vec!["video-enhance", "zzz", "copy", "render", "video"];
        classes.sort_by_key(|class| engine_rank(class));
        assert_eq!(classes, ["render", "copy", "video", "video-enhance", "zzz"]);
        let mut amd = vec!["jpeg", "enc", "dec", "dma", "gfx", "compute"];
        amd.sort_by_key(|class| engine_rank(class));
        assert_eq!(amd, ["gfx", "compute", "dma", "dec", "enc", "jpeg"]);
    }

    /// A memory graph is a share of its limit, and never leaves the scale: a counter read
    /// a moment apart from its total can briefly exceed it.
    #[test]
    fn memory_is_drawn_as_a_share_of_its_limit() {
        assert_eq!(share(1 << 30, 4 << 30), 0.25);
        assert_eq!(share(5, 4), 1.0);
        assert_eq!(share(0, 0), 0.0);
    }

    /// Every device kind is drawn in a colour of its own, the graphics card included.
    #[test]
    fn every_device_kind_has_its_own_colour() {
        let colors = device_colors();
        let kinds = [
            Kind::Cpu,
            Kind::Memory,
            Kind::Disk,
            Kind::Network,
            Kind::Gpu,
        ];
        let picked: Vec<Color> = kinds
            .iter()
            .map(|kind| colors.bands[kind.bands()[0] as usize].expect("set per device"))
            .collect();
        for (i, a) in picked.iter().enumerate() {
            for b in &picked[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    /// A name that fits is left alone; one that does not ends in an ellipsis and never
    /// exceeds the room measured for it.
    #[test]
    fn a_name_too_long_for_the_rail_says_so() {
        assert_eq!(elide("Intel I226-V", TITLE_CHARS), "Intel I226-V");
        // Exactly the budget is not too long.
        let exact: String = "x".repeat(TITLE_CHARS);
        assert_eq!(elide(&exact, TITLE_CHARS), exact);

        let cut = elide("Intel 82540EM Gigabit Ethernet Controller", TITLE_CHARS);
        assert_eq!(cut.chars().count(), TITLE_CHARS);
        assert!(cut.ends_with('…'));
        // The cut lands inside the text, not against a space left dangling before the mark.
        assert!(!cut.contains(" …"));
    }

    /// A gigabit link is spoken of in gigabits, and anything else in what it negotiated.
    ///
    /// The unit itself is not asserted on: it is localized, and the catalogue the test runs
    /// against is whatever the machine's language is. The number is the same in every one.
    #[test]
    fn a_link_speed_is_read_in_the_unit_it_is_spoken_in() {
        assert!(
            !link_speed(1000).contains("1000"),
            "a whole gigabit is spoken in gigabits"
        );
        // 2.5 gigabit is not a whole number of them, so it stays in megabits.
        assert!(link_speed(2500).contains("2500"));
        assert!(link_speed(100).contains("100"));
    }
}
