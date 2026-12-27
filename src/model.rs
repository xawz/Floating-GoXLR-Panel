//! Pure native panel model. No windows, device API calls, or hardware levels
//! live here. Coordinates are logical pixels on the approved 8px snap grid;
//! saved profile points are integer grid columns/rows as in the preview.
use crate::profile::Profile;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const SNAP: f32 = 8.0;
pub const TILE_SIZE: f32 = 48.0;
pub const GRID_COLUMNS: u32 = 18;
pub const CELL_UNITS: u32 = 6;
pub const STACK_STRIDE: u32 = 7;
pub const MIN_CANVAS_ROWS: u32 = 25;
pub const MAX_CANVAS_ROWS: u32 = 4096;
const MAX_TILES: usize = 128;
const MAX_SLOT: u32 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Mixer,
    Settings,
    Controls,
    Edges,
    Editor,
    Picker,
    Monitors,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picker {
    Add,
    Source,
    Icon,
    Link,
}
/// Settings opacity selector is UI-only; saved preferences retain separate levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpacityTarget {
    Body,
    Arrow,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Tile {
    pub id: String,
    pub source: Option<String>,
    pub icon: String,
    pub x: f32,
    pub y: f32,
}
#[derive(Debug, Clone, PartialEq)]
pub struct PanelModel {
    pub slot: u32,
    pub tiles: Vec<Tile>,
    pub edge: String,
    pub offset: f64,
    pub open: bool,
    pub opacity: u8,
    pub arrow_opacity: u8,
    pub auto_fold: bool,
    pub opacity_target: OpacityTarget,
    pub on_top: bool,
    pub width: u32,
    pub radius: u32,
    pub view: View,
    pub selected: usize,
    pub picker: Picker,
    pub source_group: String,
    pub present: bool,
    pub canvas_rows: u32,
    /// Transient viewport scroll (logical pixels), not saved to the profile.
    pub scroll: f32,
    known_slots: BTreeSet<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Point {
    column: u32,
    row: u32,
}
impl Point {
    fn from_pixels(x: f32, y: f32, rows: u32) -> Option<Self> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        Some(Self {
            column: (x / SNAP).round().clamp(0.0, GRID_COLUMNS as f32) as u32,
            row: (y / SNAP).round().clamp(0.0, rows as f32) as u32,
        })
    }
    fn fits(self, other: Self, stride: u32) -> bool {
        self.column.abs_diff(other.column) >= stride || self.row.abs_diff(other.row) >= stride
    }
    fn write(self, tile: &mut Tile) {
        tile.x = self.column as f32 * SNAP;
        tile.y = self.row as f32 * SNAP;
    }
    fn distance2(self, other: Self) -> u64 {
        let x = self.column.abs_diff(other.column) as u64;
        let y = self.row.abs_diff(other.row) as u64;
        x * x + y * y
    }
}
impl Tile {
    fn new(id: &str, source: Option<&str>, icon: &str) -> Self {
        Self {
            id: id.into(),
            source: source.map(str::to_owned),
            icon: icon.into(),
            x: f32::NAN,
            y: f32::NAN,
        }
    }
    fn point(&self) -> Option<Point> {
        Point::from_pixels(self.x, self.y, MAX_CANVAS_ROWS)
    }
    pub fn is_settings(&self) -> bool {
        self.id == "Settings" && self.source.is_none()
    }
    pub fn brightness_slot(&self) -> Option<u32> {
        self.source.as_deref().and_then(brightness_slot)
    }
}

/// Exact typed monitor slot, never a Windows DISPLAYn alias or audio ID.
pub fn brightness_slot(source: &str) -> Option<u32> {
    let raw = source.strip_prefix("display:")?;
    let slot = raw.parse::<u32>().ok()?;
    if raw == slot.to_string() && (1..=MAX_SLOT).contains(&slot) {
        Some(slot)
    } else {
        None
    }
}
fn valid_text(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
fn valid_icon(value: &str) -> bool {
    valid_text(value, 64)
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}
fn normalized_uint(v: Option<&Value>, default: u32, lo: u32, hi: u32) -> u32 {
    v.and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .map(|n| n.round().clamp(lo as f64, hi as f64) as u32)
        .unwrap_or(default)
}
fn normalized_float(v: Option<&Value>, default: f64, lo: f64, hi: f64) -> f64 {
    v.and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .map(|n| n.clamp(lo, hi))
        .unwrap_or(default)
}
fn minimum_rows(count: usize) -> u32 {
    MIN_CANVAS_ROWS
        .max((count.saturating_sub(1) as u32).saturating_mul(STACK_STRIDE))
        .min(MAX_CANVAS_ROWS)
}
fn default_tiles() -> Vec<Tile> {
    [
        ("Game", Some("Game"), "gamepad-2"),
        ("Music", Some("Music"), "music-2"),
        ("Mic", Some("Mic"), "mic"),
        ("System", Some("System"), "monitor"),
        ("Chat", Some("Chat"), "message-circle"),
        ("Settings", None, "settings"),
    ]
    .into_iter()
    .map(|(id, source, icon)| Tile::new(id, source, icon))
    .collect()
}

/// Fallback icon for an old alias or a source whose catalog is unavailable.
/// The host can supply the exact current catalog default for source swaps.
pub fn source_default_icon(source: &str) -> String {
    if brightness_slot(source).is_some() {
        return "sun".into();
    }
    let low = source.to_ascii_lowercase();
    let name = if source.starts_with("pc:out:") {
        low.trim_start_matches("pc:out:")
    } else {
        low.as_str()
    };
    let icon = match name {
        "game" | "console" => "gamepad-2",
        "music" => "music-2",
        "mic" | "mic monitor" | "micmonitor" => "mic",
        "system" => "monitor",
        "chat" => "message-circle",
        "headphones" => "headphones",
        "sample" | "sampler" => "disc-3",
        "line in" | "linein" => "audio-lines",
        "line out" | "lineout" => "speaker",
        _ if source.starts_with("pc:in:") => "mic",
        _ => "speaker",
    };
    icon.into()
}

impl PanelModel {
    pub fn from_profile(slot: u32, profile: &Profile) -> Self {
        let known_slots = profile
            .display_slots
            .values()
            .copied()
            .filter(|n| (1..=MAX_SLOT).contains(n))
            .collect();
        let mut model = Self {
            slot,
            tiles: default_tiles(),
            edge: "right".into(),
            offset: 0.5,
            open: true,
            opacity: 100,
            arrow_opacity: 70,
            auto_fold: false,
            opacity_target: OpacityTarget::Body,
            on_top: false,
            width: 250,
            radius: 24,
            view: View::Mixer,
            selected: 0,
            picker: Picker::Source,
            source_group: "playback".into(),
            present: true,
            canvas_rows: MIN_CANVAS_ROWS,
            scroll: 0.0,
            known_slots,
        };
        model.reset();
        if let Some(value) = profile.monitor_setting(slot) {
            model.restore(value);
        }
        model
    }
    /// Update the known persistent slot catalog after topology assignment.
    /// Disconnected saved slots remain valid in the profile; no tile is removed.
    pub fn update_display_slots(&mut self, profile: &Profile) {
        self.known_slots = profile
            .display_slots
            .values()
            .copied()
            .filter(|n| (1..=MAX_SLOT).contains(n))
            .collect();
    }
    fn accepts_source(&self, source: &str) -> bool {
        if !valid_text(source, 2048) {
            return false;
        }
        if source.starts_with("display:") {
            return brightness_slot(source).is_some_and(|slot| self.known_slots.contains(&slot));
        }
        true // Preserve opaque unavailable audio IDs; the host validates live operations.
    }
    fn parse_layout(&self, value: &Value) -> Option<Vec<Tile>> {
        let rows = value.as_array()?;
        if rows.is_empty() || rows.len() > MAX_TILES {
            return None;
        }
        let (mut ids, mut sources) = (BTreeSet::new(), BTreeSet::new());
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let id = row.get("id")?.as_str()?;
            let icon = row.get("icon")?.as_str()?;
            if !valid_text(id, 128) || !valid_icon(icon) || !ids.insert(id) {
                return None;
            }
            let source = row.get("source")?;
            let source = if id == "Settings" {
                if !source.is_null() {
                    return None;
                }
                None
            } else {
                let source = source.as_str()?;
                if !self.accepts_source(source) || !sources.insert(source) {
                    return None;
                }
                Some(source)
            };
            out.push(Tile::new(id, source, icon));
        }
        if !ids.contains("Settings") {
            return None;
        }
        Some(out)
    }
    fn restore(&mut self, value: &Value) {
        if let Some(edge) = value
            .get("edge")
            .and_then(Value::as_str)
            .filter(|e| matches!(*e, "top" | "right" | "bottom" | "left"))
        {
            self.edge = edge.into();
        }
        self.offset = normalized_float(value.get("offset"), self.offset, 0.0, 1.0);
        self.open = value
            .get("open")
            .and_then(Value::as_bool)
            .unwrap_or(self.open);
        self.opacity = normalized_uint(value.get("opacity"), self.opacity as u32, 0, 100) as u8;
        self.arrow_opacity = normalized_uint(value.get("arrowOpacity"), self.arrow_opacity as u32, 0, 100) as u8;
        self.auto_fold = value.get("autoFold").and_then(Value::as_bool).unwrap_or(self.auto_fold);
        self.on_top = value
            .get("onTop")
            .and_then(Value::as_bool)
            .unwrap_or(self.on_top);
        self.width = normalized_uint(value.get("width"), self.width, 206, 300);
        self.radius = normalized_uint(value.get("radius"), self.radius, 10, 32);
        self.present = value
            .get("present")
            .and_then(Value::as_bool)
            .unwrap_or(self.present);
        if let Some(layout) = value.get("layout") {
            let Some(tiles) = self.parse_layout(layout) else {
                return;
            };
            self.tiles = tiles;
        }
        // Restore saved legacy audio positions first. Adding migrated display
        // tiles must not rerun the row layout or move any already valid point.
        self.restore_canvas(value);
        if value.get("layoutVersion").and_then(Value::as_u64) != Some(2)
            && !self.tiles.iter().any(|t| t.brightness_slot().is_some())
        {
            if let Some(visible) = value.get("brightnessVisible").and_then(Value::as_array) {
                let mut seen = BTreeSet::new();
                let ids = visible
                    .iter()
                    .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
                    .filter(|n| self.known_slots.contains(n) && seen.insert(*n))
                    .collect::<Vec<_>>();
                for slot in ids {
                    self.migrate_brightness(slot);
                }
            }
        }
        self.selected = 0;
    }
    fn restore_canvas(&mut self, value: &Value) {
        let explicit = value.get("canvasLayout").and_then(Value::as_object);
        let old_free = if value.get("arrangement").and_then(Value::as_str) == Some("free") {
            value.get("freeLayout").and_then(Value::as_object)
        } else {
            None
        };
        let old_rows = old_free
            .and_then(|m| m.get("height"))
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite())
            .map(|h| {
                ((h - TILE_SIZE as f64) / SNAP as f64)
                    .ceil()
                    .clamp(1.0, 150.0) as u32
            })
            .unwrap_or(MIN_CANVAS_ROWS);
        self.canvas_rows = normalized_uint(
            explicit.and_then(|m| m.get("rows")),
            old_rows,
            1,
            MAX_CANVAS_ROWS,
        )
        .max(minimum_rows(self.tiles.len()));
        for tile in &mut self.tiles {
            tile.x = f32::NAN;
            tile.y = f32::NAN;
        }
        if explicit.is_none() && old_free.is_none() {
            let columns = normalized_uint(value.get("columns"), 3, 1, 4) as usize;
            let old = value
                .get("rows")
                .and_then(Value::as_array)
                .map(|v| {
                    v.iter()
                        .filter_map(Value::as_u64)
                        .map(|n| n as usize)
                        .collect::<Vec<_>>()
                })
                .filter(|rows| {
                    !rows.is_empty()
                        && rows.iter().all(|n| (1..=4).contains(n))
                        && rows.iter().sum::<usize>() == self.tiles.len()
                });
            self.seed_rows(&old.unwrap_or_else(|| uniform_rows(self.tiles.len(), columns)));
            return;
        }
        for index in 0..self.tiles.len() {
            let id = &self.tiles[index].id;
            let point = explicit
                .and_then(|m| m.get("points"))
                .and_then(|m| m.get(id));
            let prior = old_free
                .and_then(|m| m.get("points"))
                .and_then(|m| m.get(id));
            let target = point
                .and_then(|p| {
                    Some(Point {
                        column: normalized_uint(Some(p.get("column")?), 0, 0, GRID_COLUMNS),
                        row: normalized_uint(Some(p.get("row")?), 0, 0, self.canvas_rows),
                    })
                })
                .or_else(|| {
                    prior.and_then(|p| {
                        Some(Point {
                            column: (p.get("x")?.as_f64()?.clamp(0.0, 1.0) * GRID_COLUMNS as f64)
                                .round() as u32,
                            row: (p.get("y")?.as_f64()?.clamp(0.0, 1.0) * old_rows as f64).round()
                                as u32,
                        })
                    })
                });
            if let Some(target) = target {
                let snapped = if self.free(index, target, CELL_UNITS) {
                    Some(target)
                } else {
                    self.nearest_free(index, target)
                };
                if let Some(snapped) = snapped {
                    snapped.write(&mut self.tiles[index]);
                }
            }
        }
        if self.tiles.iter().all(|t| t.point().is_none()) {
            self.seed_rows(&uniform_rows(self.tiles.len(), 3));
            return;
        }
        self.prepare_canvas();
    }
    fn seed_rows(&mut self, rows: &[usize]) {
        if rows.is_empty() {
            return;
        }
        let widest = *rows.iter().max().unwrap_or(&1);
        let top = self
            .canvas_rows
            .saturating_sub((rows.len().saturating_sub(1) as u32) * STACK_STRIDE)
            / 2;
        let mut index = 0;
        for (row, size) in rows.iter().copied().enumerate() {
            for column in 0..size {
                let fraction = if widest == 1 {
                    0.5
                } else {
                    (column as f64 + (widest - size) as f64 / 2.0) / (widest - 1) as f64
                };
                if let Some(tile) = self.tiles.get_mut(index) {
                    Point {
                        column: (fraction * GRID_COLUMNS as f64).round() as u32,
                        row: top + row as u32 * STACK_STRIDE,
                    }
                    .write(tile);
                }
                index += 1;
            }
        }
    }
    fn free(&self, index: usize, point: Point, stride: u32) -> bool {
        self.tiles
            .iter()
            .enumerate()
            .all(|(i, t)| i == index || t.point().is_none_or(|other| point.fits(other, stride)))
    }
    fn nearest_free(&self, index: usize, target: Point) -> Option<Point> {
        if self.free(index, target, CELL_UNITS) {
            return Some(target);
        }
        let mut best = None;
        for row in 0..=self.canvas_rows {
            for column in 0..=GRID_COLUMNS {
                let point = Point { row, column };
                let score = (point.distance2(target), row, column);
                if best
                    .as_ref()
                    .is_some_and(|(previous, _)| score >= *previous)
                    || !self.free(index, point, CELL_UNITS)
                {
                    continue;
                }
                best = Some((score, point));
            }
        }
        best.map(|(_, p)| p)
    }
    fn first_free(&self, index: usize) -> Option<Point> {
        for row in 0..=self.canvas_rows {
            for column in 0..=GRID_COLUMNS {
                let p = Point { row, column };
                if self.free(index, p, CELL_UNITS) {
                    return Some(p);
                }
            }
        }
        None
    }
    fn compact_brightness_spot(&self, index: usize) -> Option<Point> {
        let points: Vec<_> = self
            .tiles
            .iter()
            .enumerate()
            .filter_map(|(i, t)| if i == index { None } else { t.point() })
            .collect();
        if points.is_empty() {
            return self.first_free(index);
        }
        let columns: BTreeSet<_> = points.iter().map(|p| p.column).collect();
        let rows: BTreeSet<_> = points.iter().map(|p| p.row).collect();
        let left = *columns.first().unwrap();
        let right = *columns.last().unwrap();
        let top = *rows.first().unwrap();
        let bottom = *rows.last().unwrap();
        let mut best = None;
        for stride in [STACK_STRIDE, CELL_UNITS] {
            for row in 0..=self.canvas_rows {
                for column in 0..=GRID_COLUMNS {
                    let p = Point { row, column };
                    let score = (
                        (right.max(column) - left.min(column) + CELL_UNITS) as u64
                            * (bottom.max(row) - top.min(row) + CELL_UNITS) as u64,
                        u8::from(!columns.contains(&column)),
                        u8::from(row < top),
                        u8::from(!rows.contains(&row)),
                        row.abs_diff(bottom),
                        column,
                        row,
                    );
                    if best.as_ref().is_some_and(|(prior, _)| score >= *prior)
                        || !points.iter().all(|other| p.fits(*other, stride))
                    {
                        continue;
                    }
                    best = Some((score, p));
                }
            }
            if best.is_some() {
                break;
            }
        }
        best.map(|(_, point)| point)
    }
    fn place_new(&mut self, index: usize) -> bool {
        self.canvas_rows = self.canvas_rows.max(minimum_rows(self.tiles.len()));
        let brightness = self.tiles[index].brightness_slot().is_some();
        for _ in 0..2 {
            let p = if brightness {
                self.compact_brightness_spot(index)
            } else {
                self.first_free(index)
            };
            if let Some(p) = p {
                p.write(&mut self.tiles[index]);
                return true;
            }
            self.canvas_rows = self
                .canvas_rows
                .saturating_add(STACK_STRIDE)
                .min(MAX_CANVAS_ROWS);
        }
        false
    }
    fn prepare_canvas(&mut self) {
        self.canvas_rows = self.canvas_rows.max(minimum_rows(self.tiles.len()));
        for index in 0..self.tiles.len() {
            if self.tiles[index].point().is_none() {
                let _ = self.place_new(index);
            }
        }
    }
    fn unique_id(&self, prefix: &str) -> String {
        for i in 1..=(MAX_TILES + 1) {
            let id = format!("{prefix}-{i}");
            if !self.tiles.iter().any(|t| t.id == id) {
                return id;
            }
        }
        unreachable!("bounded tile count")
    }
    fn migrate_brightness(&mut self, slot: u32) {
        let source = format!("display:{slot}");
        if !self.accepts_source(&source)
            || self
                .tiles
                .iter()
                .any(|t| t.source.as_deref() == Some(source.as_str()))
            || self.tiles.len() >= MAX_TILES
        {
            return;
        }
        let mut id = format!("brightness-{slot}");
        let mut suffix = 1;
        while self.tiles.iter().any(|t| t.id == id) {
            id = format!("brightness-{slot}-{suffix}");
            suffix += 1;
        }
        self.tiles.push(Tile::new(&id, Some(&source), "sun"));
        if !self.place_new(self.tiles.len() - 1) {
            self.tiles.pop();
        }
    }
    pub fn layout_bounds(&self) -> (f32, f32, f32, f32) {
        let mut finite = self
            .tiles
            .iter()
            .filter(|t| t.x.is_finite() && t.y.is_finite());
        let Some(first) = finite.next() else {
            return (0.0, 0.0, 0.0, 0.0);
        };
        finite.fold(
            (first.x, first.y, first.x, first.y),
            |(left, top, right, bottom), tile| {
                (
                    left.min(tile.x),
                    top.min(tile.y),
                    right.max(tile.x),
                    bottom.max(tile.y),
                )
            },
        )
    }
    /// Full per-monitor preference payload; wrap this in the profile's
    /// privateContent.monitors[slot] transaction. Never includes hardware values.
    pub fn preferences(&self) -> Value {
        let layout = self
            .tiles
            .iter()
            .map(|t| json!({"id":t.id,"source":t.source,"icon":t.icon}))
            .collect::<Vec<_>>();
        let points = self
            .tiles
            .iter()
            .filter_map(|t| {
                t.point()
                    .map(|p| (t.id.clone(), json!({"column":p.column,"row":p.row})))
            })
            .collect::<BTreeMap<_, _>>();
        let visible = self
            .tiles
            .iter()
            .filter_map(Tile::brightness_slot)
            .collect::<Vec<_>>();
        json!({"present":self.present,"edge":self.edge,"offset":self.offset,"open":self.open,"opacity":self.opacity,"arrowOpacity":self.arrow_opacity,"autoFold":self.auto_fold,"onTop":self.on_top,"width":self.width,"radius":self.radius,"layout":layout,"canvasLayout":{"rows":self.canvas_rows,"points":points},"layoutVersion":2,"brightnessVisible":visible})
    }
    pub fn add(&mut self, source: &str, icon: &str) -> bool {
        self.add_canonical(source, icon, &|s| s.to_owned())
    }
    pub fn add_canonical(
        &mut self,
        source: &str,
        icon: &str,
        canonical: &impl Fn(&str) -> String,
    ) -> bool {
        if self.tiles.len() >= MAX_TILES || !self.accepts_source(source) || !valid_icon(icon) {
            return false;
        }
        let target = canonical(source);
        if self.tiles.iter().any(|tile| {
            tile.source
                .as_deref()
                .is_some_and(|s| canonical(s) == target)
        }) {
            return false;
        }
        let id = self.unique_id(if brightness_slot(source).is_some() {
            "brightness"
        } else {
            "audio"
        });
        self.tiles.push(Tile::new(&id, Some(source), icon));
        let index = self.tiles.len() - 1;
        if !self.place_new(index) {
            self.tiles.pop();
            return false;
        }
        self.selected = index;
        true
    }
    pub fn source(&mut self, source: &str, icon: &str) -> bool {
        self.source_canonical(source, icon, &|s| s.to_owned())
    }
    pub fn source_canonical(
        &mut self,
        source: &str,
        icon: &str,
        canonical: &impl Fn(&str) -> String,
    ) -> bool {
        self.source_with_catalog(source, icon, canonical, &|s| {
            source_default_icon(&canonical(s))
        })
    }
    /// Swap a source already assigned to another tile, preserving both tile
    /// IDs/points and custom icons. The exact catalog determines default icons.
    pub fn source_with_catalog(
        &mut self,
        source: &str,
        icon: &str,
        canonical: &impl Fn(&str) -> String,
        default_icon: &impl Fn(&str) -> String,
    ) -> bool {
        if !self.accepts_source(source) || !valid_icon(icon) {
            return false;
        }
        let Some(previous) = self.tiles.get(self.selected).and_then(|t| t.source.clone()) else {
            return false;
        };
        if previous == source {
            return false;
        }
        let target = canonical(source);
        let previous_target = canonical(&previous);
        let other = if target != previous_target {
            self.tiles
                .iter()
                .enumerate()
                .find(|(index, t)| {
                    *index != self.selected
                        && t.source.as_deref().is_some_and(|s| canonical(s) == target)
                })
                .map(|(i, _)| i)
        } else {
            None
        };
        if let Some(other) = other {
            let tile = &mut self.tiles[other];
            if tile
                .source
                .as_deref()
                .is_some_and(|old| tile.icon == default_icon(old))
            {
                let replacement = default_icon(&previous);
                tile.icon = if valid_icon(&replacement) {
                    replacement
                } else {
                    source_default_icon(&previous)
                };
            }
            tile.source = Some(previous.clone());
        }
        let selected = &mut self.tiles[self.selected];
        if selected.icon == default_icon(&previous) {
            selected.icon = icon.to_owned();
        }
        selected.source = Some(source.into());
        true
    }
    pub fn icon(&mut self, icon: &str) -> bool {
        if !valid_icon(icon) {
            return false;
        }
        let Some(tile) = self.tiles.get_mut(self.selected) else {
            return false;
        };
        if tile.icon == icon {
            return false;
        }
        tile.icon = icon.into();
        true
    }
    pub fn remove(&mut self) -> bool {
        if self
            .tiles
            .get(self.selected)
            .is_none_or(|t| t.is_settings() || t.source.is_none())
        {
            return false;
        }
        self.tiles.remove(self.selected);
        self.selected = self.selected.min(self.tiles.len() - 1);
        true
    }
    pub fn select(&mut self, index: usize) -> bool {
        if index >= self.tiles.len() {
            false
        } else {
            self.selected = index;
            true
        }
    }
    pub fn move_tile(&mut self, index: usize, x: f32, y: f32) -> bool {
        if index >= self.tiles.len() {
            return false;
        }
        let Some(target) = Point::from_pixels(x, y, self.canvas_rows) else {
            return false;
        };
        let Some(p) = self.nearest_free(index, target) else {
            return false;
        };
        let changed = self.tiles[index].point() != Some(p);
        p.write(&mut self.tiles[index]);
        self.selected = index;
        changed
    }
    pub fn reset(&mut self) {
        self.canvas_rows = minimum_rows(self.tiles.len());
        self.seed_rows(&uniform_rows(self.tiles.len(), 3));
    }
    pub fn stack(&mut self) {
        self.canvas_rows = self.canvas_rows.max(minimum_rows(self.tiles.len()));
        let mut indices: Vec<_> = (0..self.tiles.len()).collect();
        indices.sort_by_key(|&i| {
            self.tiles[i]
                .point()
                .map(|p| (p.row, p.column))
                .unwrap_or((u32::MAX, u32::MAX))
        });
        let top = self
            .canvas_rows
            .saturating_sub((indices.len().saturating_sub(1) as u32) * STACK_STRIDE)
            / 2;
        for (index, i) in indices.into_iter().enumerate() {
            Point {
                column: GRID_COLUMNS / 2,
                row: top + index as u32 * STACK_STRIDE,
            }
            .write(&mut self.tiles[i]);
        }
    }
    pub fn set_view(&mut self, view: View) {
        if self.view != view {
            self.view = view;
            self.scroll = 0.0;
        }
    }
    pub fn back(&mut self) {
        match self.view {
            View::Picker => self.set_view(View::Editor),
            View::Editor | View::Controls | View::Edges | View::Monitors => {
                self.set_view(View::Settings)
            }
            View::Settings => self.set_view(View::Mixer),
            View::Mixer => self.open = false,
        }
    }
    pub fn set_source_group(&mut self, group: &str) -> bool {
        if matches!(group, "playback" | "recording" | "goxlr" | "brightness") {
            self.source_group = group.into();
            self.scroll = 0.0;
            true
        } else {
            false
        }
    }
}
fn uniform_rows(count: usize, columns: usize) -> Vec<usize> {
    let columns = columns.clamp(1, 4);
    (0..count.div_ceil(columns))
        .map(|index| columns.min(count - index * columns))
        .collect()
}

/// Canonical disjoint, transitive groups. A display is never linked twice.
pub fn normalize_brightness_links(groups: &[Vec<u32>]) -> Vec<Vec<u32>> {
    let mut out: Vec<BTreeSet<u32>> = Vec::new();
    for entry in groups {
        let mut group: BTreeSet<_> = entry
            .iter()
            .copied()
            .filter(|id| (1..=MAX_SLOT).contains(id))
            .collect();
        if group.len() < 2 {
            continue;
        }
        let mut index = 0;
        while index < out.len() {
            if out[index].iter().any(|s| group.contains(s)) {
                group.extend(out.remove(index));
            } else {
                index += 1;
            }
        }
        out.push(group);
    }
    let mut sorted = out
        .into_iter()
        .map(|s| s.into_iter().collect::<Vec<_>>())
        .collect::<Vec<_>>();
    sorted.sort();
    sorted
}
pub fn link_group(groups: &[Vec<u32>], slot: u32) -> Vec<u32> {
    normalize_brightness_links(groups)
        .into_iter()
        .find(|g| g.contains(&slot))
        .unwrap_or_else(|| vec![slot])
}
/// Toggle only the selected physical peer. Unlinking one member leaves the
/// remaining members linked, and neither operation changes any brightness.
pub fn toggle_brightness_link(groups: &mut Vec<Vec<u32>>, source: u32, peer: u32) -> bool {
    if source == peer || !(1..=MAX_SLOT).contains(&source) || !(1..=MAX_SLOT).contains(&peer) {
        return false;
    }
    let mut normalized = normalize_brightness_links(groups);
    if link_group(&normalized, source).contains(&peer) {
        for group in &mut normalized {
            if group.contains(&source) {
                group.retain(|id| *id != peer);
            }
        }
    } else {
        normalized.push(vec![source, peer]);
    }
    *groups = normalize_brightness_links(&normalized);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    fn profile() -> Profile {
        let mut p = Profile::default();
        p.display_slots = BTreeMap::from([
            ("primary".into(), 1),
            ("left".into(), 2),
            ("right".into(), 3),
        ]);
        p
    }
    fn with_monitor(value: Value) -> Profile {
        let mut p = profile();
        p.widget_state = json!({"privateContent":{"monitors":{"1":value}}});
        p
    }
    fn no_overlap(p: &PanelModel) {
        for (i, a) in p.tiles.iter().enumerate() {
            for (bi, b) in p.tiles.iter().enumerate() {
                if i != bi {
                    assert!(a.point().unwrap().fits(b.point().unwrap(), CELL_UNITS));
                }
            }
        }
    }
    #[test]
    fn original_six_positions() {
        let p = PanelModel::from_profile(1, &profile());
        assert_eq!(p.tiles.len(), 6);
        assert_eq!(p.layout_bounds(), (0.0, 112.0, 144.0, 168.0));
        assert_eq!(p.preferences()["brightnessVisible"], json!([]));
        assert_eq!(p.preferences()["layoutVersion"], 2);
        no_overlap(&p);
    }
    #[test]
    fn migrate_visible_preserves_custom_points() {
        let original = PanelModel::from_profile(1, &profile());
        let mut saved = original.preferences();
        saved.as_object_mut().unwrap().remove("layoutVersion");
        saved["brightnessVisible"] = json!([2, 3]);
        saved["canvasLayout"] = json!({"rows":48,"points":{"Game":{"column":0,"row":4},"Music":{"column":6,"row":4},"Mic":{"column":12,"row":4},"System":{"column":0,"row":14},"Chat":{"column":6,"row":14},"Settings":{"column":12,"row":23}}});
        let p = PanelModel::from_profile(1, &with_monitor(saved.clone()));
        let result = p.preferences();
        assert_eq!(p.tiles.len(), 8);
        assert_eq!(result["brightnessVisible"], json!([2, 3]));
        for tile in &original.tiles {
            assert_eq!(
                result["canvasLayout"]["points"][&tile.id],
                saved["canvasLayout"]["points"][&tile.id]
            );
        }
        no_overlap(&p);
        let restored = PanelModel::from_profile(1, &with_monitor(result.clone()));
        assert_eq!(restored.preferences(), result);
    }
    #[test]
    fn version2_empty_does_not_readd_stale_visibility() {
        let mut saved = PanelModel::from_profile(1, &profile()).preferences();
        saved["brightnessVisible"] = json!([1, 2, 3]);
        let p = PanelModel::from_profile(1, &with_monitor(saved));
        assert_eq!(p.tiles.len(), 6);
        assert_eq!(p.preferences()["brightnessVisible"], json!([]));
    }
    #[test]
    fn explicit_legacy_hide_all_and_missing_keep_six() {
        let mut saved = PanelModel::from_profile(1, &profile()).preferences();
        saved.as_object_mut().unwrap().remove("layoutVersion");
        for visibility in [None, Some(json!([]))] {
            if let Some(value) = visibility {
                saved["brightnessVisible"] = value;
            } else {
                saved.as_object_mut().unwrap().remove("brightnessVisible");
            }
            assert_eq!(
                PanelModel::from_profile(1, &with_monitor(saved.clone()))
                    .tiles
                    .len(),
                6
            );
        }
    }
    #[test]
    fn legacy_visibility_order_and_topology_update() {
        let mut saved = PanelModel::from_profile(1, &profile()).preferences();
        saved.as_object_mut().unwrap().remove("layoutVersion");
        saved["brightnessVisible"] = json!([3, 1, 2, 3]);
        let mut panel = PanelModel::from_profile(1, &with_monitor(saved));
        assert_eq!(panel.preferences()["brightnessVisible"], json!([3, 1, 2]));
        assert!(!panel.add("display:4", "sun"));
        let mut known = profile();
        known.display_slots.insert("new".into(), 4);
        panel.update_display_slots(&known);
        assert!(panel.add("display:4", "sun"));
        no_overlap(&panel);
    }
    #[test]
    fn typed_sources_swap_without_changing_positions() {
        let mut p = PanelModel::from_profile(1, &profile());
        assert!(p.add("display:2", "sun"));
        let brightness = p.selected;
        let original = p.tiles.clone();
        assert!(!p.add("display:2", "sun"));
        assert!(!p.add("display:4", "sun"));
        assert!(!p.add("display:02", "sun"));
        p.select(0);
        assert!(p.source("display:2", "sun"));
        assert_eq!(p.tiles[0].source.as_deref(), Some("display:2"));
        assert_eq!(p.tiles[brightness].source.as_deref(), Some("Game"));
        assert_eq!(p.tiles[brightness].icon, "gamepad-2");
        for (i, t) in p.tiles.iter().enumerate() {
            assert_eq!(
                (&t.id, t.x, t.y),
                (&original[i].id, original[i].x, original[i].y)
            );
        }
        no_overlap(&p);
    }
    #[test]
    fn canonical_audio_alias_and_custom_icon() {
        let mut p = PanelModel::from_profile(1, &profile());
        let key = |s: &str| {
            if s == "pc:out:game" {
                "Game".into()
            } else {
                s.to_owned()
            }
        };
        assert!(!p.add_canonical("pc:out:game", "gamepad-2", &key));
        p.select(0);
        assert!(p.icon("headphones"));
        assert!(p.source_canonical("pc:out:game", "gamepad-2", &key));
        assert_eq!(p.tiles[0].icon, "headphones");
        p.select(5);
        assert!(!p.remove());
        assert!(!p.source("display:2", "sun"));
    }
    #[test]
    fn free_board_snap_reset_stack() {
        let mut p = PanelModel::from_profile(1, &profile());
        let rest = p.tiles[1..].to_vec();
        assert!(p.move_tile(0, 27.9, 9.5));
        assert_eq!((p.tiles[0].x, p.tiles[0].y), (24.0, 8.0));
        assert_eq!(&p.tiles[1..], &rest);
        assert!(!p.move_tile(0, f32::NAN, 5.0));
        no_overlap(&p);
        p.stack();
        assert!(p.tiles.iter().all(|t| t.x == 72.0));
        no_overlap(&p);
        p.reset();
        assert_eq!(p.layout_bounds(), (0.0, 112.0, 144.0, 168.0));
    }
    #[test]
    fn link_transitive_peer_unlink() {
        let mut g = vec![];
        assert!(toggle_brightness_link(&mut g, 2, 1));
        assert!(toggle_brightness_link(&mut g, 1, 3));
        assert_eq!(g, vec![vec![1, 2, 3]]);
        assert!(toggle_brightness_link(&mut g, 1, 2));
        assert_eq!(g, vec![vec![1, 3]]);
        assert_eq!(link_group(&g, 2), vec![2]);
        assert!(!toggle_brightness_link(&mut g, 1, 1));
        assert_eq!(
            normalize_brightness_links(&[vec![1, 2, 2], vec![2, 3, 99]]),
            vec![vec![1, 2, 3]]
        );
    }
    #[test]
    fn idle_opacity_zero_and_legacy_values_roundtrip() {
        assert_eq!(PanelModel::from_profile(1, &profile()).opacity, 100);
        for opacity in [0u8, 1, 29, 30, 67, 100] {
            let mut p = with_monitor(json!({"opacity":opacity}));
            let model = PanelModel::from_profile(1, &p);
            assert_eq!(model.opacity, opacity);
            let value = model.preferences();
            assert_eq!(value["opacity"], json!(opacity));
            p.merge_widget_state(1, &json!({"privateContent":{"monitors":{"1":value}}}), true).unwrap();
            assert_eq!(PanelModel::from_profile(1, &p).opacity, opacity);
        }
    }
    #[test]
    fn arrow_opacity_and_auto_fold_roundtrip_independently() {
        let mut p = profile();
        let mut first = PanelModel::from_profile(1, &p);
        let mut other = PanelModel::from_profile(2, &p);
        assert_eq!((first.opacity, first.arrow_opacity, first.auto_fold, first.opacity_target), (100,70,false,OpacityTarget::Body));
        let legacy = with_monitor(json!({"opacity":37,"open":false}));
        let legacy_panel = PanelModel::from_profile(1, &legacy);
        assert_eq!((legacy_panel.opacity,legacy_panel.arrow_opacity,legacy_panel.auto_fold,legacy_panel.open),(37,70,false,false));
        first.opacity=41; first.arrow_opacity=0; first.auto_fold=true;
        first.opacity_target=OpacityTarget::Arrow;
        other.opacity=0; other.arrow_opacity=100; other.auto_fold=false;
        let incoming=json!({"privateContent":{"monitors":{"1":first.preferences(),"2":other.preferences()}}});
        assert!(first.preferences().get("opacityTarget").is_none());
        p.merge_widget_state(1,&incoming,true).unwrap();
        let restored=PanelModel::from_profile(1,&p);
        assert_eq!(restored.preferences(),first.preferences());
        assert_eq!(restored.opacity_target,OpacityTarget::Body);
        assert_eq!(PanelModel::from_profile(2,&p).preferences(),other.preferences());
    }
    #[test]
    fn preference_merge_roundtrip() {
        let mut p = profile();
        let mut panel = PanelModel::from_profile(1, &p);
        panel.add("display:3", "sun");
        panel.opacity = 67;
        let value = panel.preferences();
        let incoming = json!({"privateContent":{"monitors":{"1":value}}});
        p.merge_widget_state(1, &incoming, true).unwrap();
        let restored = PanelModel::from_profile(1, &p);
        assert_eq!(restored.preferences(), panel.preferences());
        assert!(restored.preferences().get("audio").is_none());
        assert!(restored.preferences().get("brightness").is_none());
    }
}
