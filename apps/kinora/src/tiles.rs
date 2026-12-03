//! Floating camera tiles: pure layout maths (no iced), unit tested.
//!
//! Tiles are 16:9 and live in an "area" (the whole app content area). Positions are stored
//! normalised so they survive window resizes and fullscreen toggles: `x` and `y` are fractions
//! of the area width and height, `w` is a fraction of the area width (the height follows from
//! the aspect). Everything here works in logical pixels once converted with [`NRect::px`].
//! See `docs/TOGETHER_V2.md` section 9.4.

use std::collections::HashMap;

/// Tile aspect (width / height).
pub const ASPECT: f32 = 16.0 / 9.0;
/// Distance kept from the area edges when snapping and arranging.
pub const INSET: f32 = 16.0;
/// Gap between snapped or arranged tiles.
pub const GAP: f32 = 8.0;
/// Snap capture distance.
pub const SNAP: f32 = 12.0;
pub const MIN_W: f32 = 120.0;
/// Largest tile width as a fraction of the area width.
pub const MAX_FRAC: f32 = 0.6;
/// A spotlighted tile takes this fraction of the area width.
pub const SPOTLIGHT_FRAC: f32 = 0.7;
/// Default placement avoids the title strip and the transport.
pub const SAFE_TOP: f32 = 56.0;
pub const SAFE_BOTTOM: f32 = 120.0;
/// Edge and corner resize hit sizes.
pub const EDGE_HIT: f32 = 8.0;
pub const CORNER_HIT: f32 = 12.0;
/// Keyboard nudge distances.
pub const NUDGE: f32 = 16.0;
pub const NUDGE_BIG: f32 = 64.0;
/// Chip size (avatar disc plus name).
pub const CHIP_W: f32 = 148.0;
pub const CHIP_H: f32 = 36.0;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Size {
    pub w: f32,
    pub h: f32,
}

impl Size {
    pub fn new(w: f32, h: f32) -> Self {
        Self { w, h }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// A rectangle in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// A 16:9 tile of width `w`.
    pub fn tile(x: f32, y: f32, w: f32) -> Self {
        Self::new(x, y, w, w / ASPECT)
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }

    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() - 0.01
            && o.x < self.right() - 0.01
            && self.y < o.bottom() - 0.01
            && o.y < self.bottom() - 0.01
    }

    pub fn inflate(&self, d: f32) -> Rect {
        Rect::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }
}

/// Normalised tile rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
}

impl NRect {
    pub fn px(&self, area: Size) -> Rect {
        Rect::tile(self.x * area.w, self.y * area.h, self.w * area.w)
    }

    pub fn from_px(r: Rect, area: Size) -> NRect {
        let (aw, ah) = (area.w.max(1.0), area.h.max(1.0));
        NRect {
            x: r.x / aw,
            y: r.y / ah,
            w: r.w / aw,
        }
    }
}

// ---- clamp ---------------------------------------------------------------------------------

/// Largest tile width allowed in `area`.
pub fn max_width(area: Size) -> f32 {
    // Never taller than 85 % of the area, never wider than 60 %.
    (area.w * MAX_FRAC).min(area.h * 0.85 * ASPECT).max(MIN_W)
}

/// Clamp size to the min and max and keep at least 40 px (or 25 %) of the tile on screen.
pub fn clamp(r: Rect, area: Size) -> Rect {
    let w = r.w.clamp(MIN_W, max_width(area));
    let h = w / ASPECT;
    let keep_x = (w * 0.25).max(40.0).min(w);
    let keep_y = (h * 0.25).max(40.0).min(h);
    let x = r.x.clamp(keep_x - w, (area.w - keep_x).max(keep_x - w));
    let y = r.y.clamp(keep_y - h, (area.h - keep_y).max(keep_y - h));
    Rect::new(x, y, w, h)
}

// ---- snapping ------------------------------------------------------------------------------

/// A guide line to draw while snapped to the area centre.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Guide {
    pub vertical: bool,
    pub at: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapped {
    pub rect: Rect,
    pub guides: Vec<Guide>,
}

fn best(candidates: &[f32], value: f32) -> Option<f32> {
    candidates
        .iter()
        .copied()
        .filter(|c| (c - value).abs() <= SNAP)
        .min_by(|a, b| {
            (a - value)
                .abs()
                .partial_cmp(&(b - value).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

/// Snap `r` (position only) to the area edges (16 px inset), the area centre lines and the
/// other tiles (8 px gap, or flush edges). `alt` disables snapping.
pub fn snap(r: Rect, area: Size, others: &[Rect], alt: bool) -> Snapped {
    if alt {
        return Snapped {
            rect: r,
            guides: Vec::new(),
        };
    }
    let mut xs: Vec<f32> = vec![INSET, area.w - INSET - r.w];
    let mut ys: Vec<f32> = vec![INSET, area.h - INSET - r.h];
    let centre_x = (area.w - r.w) / 2.0;
    let centre_y = (area.h - r.h) / 2.0;
    let mut guide_x = false;
    let mut guide_y = false;
    for o in others {
        xs.extend([o.right() + GAP, o.x - GAP - r.w, o.x, o.right() - r.w]);
        ys.extend([o.bottom() + GAP, o.y - GAP - r.h, o.y, o.bottom() - r.h]);
    }
    let mut out = r;
    // Edge and tile candidates win over the centre line when both are in range.
    match best(&xs, r.x) {
        Some(x) => out.x = x,
        None => {
            if (centre_x - r.x).abs() <= SNAP {
                out.x = centre_x;
                guide_x = true;
            }
        }
    }
    match best(&ys, r.y) {
        Some(y) => out.y = y,
        None => {
            if (centre_y - r.y).abs() <= SNAP {
                out.y = centre_y;
                guide_y = true;
            }
        }
    }
    let mut guides = Vec::new();
    if guide_x {
        guides.push(Guide {
            vertical: true,
            at: area.w / 2.0,
        });
    }
    if guide_y {
        guides.push(Guide {
            vertical: false,
            at: area.h / 2.0,
        });
    }
    Snapped { rect: out, guides }
}

// ---- hit testing and resize ----------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    N,
    E,
    S,
    W,
    NE,
    NW,
    SE,
    SW,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// The hover menu button.
    More,
    Resize(Edge),
    Move,
}

/// Rectangle of the "more" button inside a tile.
pub fn more_rect(r: Rect) -> Rect {
    Rect::new(r.right() - 30.0, r.y + 6.0, 24.0, 24.0)
}

/// What a point does on a tile, or `None` when it is outside. The handles straddle the border:
/// the zone reaches half its size outside the tile. `more_visible` is true while the hover menu
/// button is drawn.
pub fn hit(r: Rect, p: Point, more_visible: bool) -> Option<Hit> {
    let reach = CORNER_HIT / 2.0;
    if !r.inflate(reach).contains(p) {
        return None;
    }
    if more_visible && more_rect(r).contains(p) {
        return Some(Hit::More);
    }
    let left = p.x < r.x + CORNER_HIT && p.x >= r.x - reach;
    let right = p.x >= r.right() - CORNER_HIT && p.x < r.right() + reach;
    let top = p.y < r.y + CORNER_HIT && p.y >= r.y - reach;
    let bottom = p.y >= r.bottom() - CORNER_HIT && p.y < r.bottom() + reach;
    let corner = match (left, right, top, bottom) {
        (true, _, true, _) => Some(Edge::NW),
        (_, true, true, _) => Some(Edge::NE),
        (true, _, _, true) => Some(Edge::SW),
        (_, true, _, true) => Some(Edge::SE),
        _ => None,
    };
    if let Some(c) = corner {
        return Some(Hit::Resize(c));
    }
    let half = EDGE_HIT / 2.0;
    if p.x < r.x + half {
        return Some(Hit::Resize(Edge::W));
    }
    if p.x >= r.right() - half {
        return Some(Hit::Resize(Edge::E));
    }
    if p.y < r.y + half {
        return Some(Hit::Resize(Edge::N));
    }
    if p.y >= r.bottom() - half {
        return Some(Hit::Resize(Edge::S));
    }
    if r.contains(p) { Some(Hit::Move) } else { None }
}

/// Resize `start` by dragging `edge` to cursor `p`, keeping the aspect and anchoring the
/// opposite edge (centred on the other axis for plain edges).
pub fn resize(start: Rect, edge: Edge, p: Point, area: Size) -> Rect {
    let raw_w = match edge {
        Edge::E => p.x - start.x,
        Edge::W => start.right() - p.x,
        Edge::S => (p.y - start.y) * ASPECT,
        Edge::N => (start.bottom() - p.y) * ASPECT,
        Edge::SE => (p.x - start.x).max((p.y - start.y) * ASPECT),
        Edge::SW => (start.right() - p.x).max((p.y - start.y) * ASPECT),
        Edge::NE => (p.x - start.x).max((start.bottom() - p.y) * ASPECT),
        Edge::NW => (start.right() - p.x).max((start.bottom() - p.y) * ASPECT),
    };
    let w = raw_w.clamp(MIN_W, max_width(area));
    let h = w / ASPECT;
    let (x, y) = match edge {
        Edge::E => (start.x, start.y + (start.h - h) / 2.0),
        Edge::W => (start.right() - w, start.y + (start.h - h) / 2.0),
        Edge::S => (start.x + (start.w - w) / 2.0, start.y),
        Edge::N => (start.x + (start.w - w) / 2.0, start.bottom() - h),
        Edge::SE => (start.x, start.y),
        Edge::SW => (start.right() - w, start.y),
        Edge::NE => (start.x, start.bottom() - h),
        Edge::NW => (start.right() - w, start.bottom() - h),
    };
    Rect::new(x, y, w, h)
}

// ---- arrange -------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Preset {
    /// A column (or columns) at the right edge.
    #[default]
    DockRight,
    /// A row (or rows) at the bottom edge.
    DockBottom,
    /// A compact grid in the bottom-right corner.
    Grid,
}

impl Preset {
    pub fn next(self) -> Preset {
        match self {
            Preset::DockRight => Preset::DockBottom,
            Preset::DockBottom => Preset::Grid,
            Preset::Grid => Preset::DockRight,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Preset::DockRight => "dock-right",
            Preset::DockBottom => "dock-bottom",
            Preset::Grid => "grid",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Preset::DockRight => "Dock right",
            Preset::DockBottom => "Dock bottom",
            Preset::Grid => "Grid",
        }
    }

    pub fn from_id(id: &str) -> Option<Preset> {
        [Preset::DockRight, Preset::DockBottom, Preset::Grid]
            .into_iter()
            .find(|p| p.id() == id)
    }
}

/// Columns and rows used by `preset` for `n` tiles of width `w`.
fn grid_for(preset: Preset, n: usize, w: f32, area: Size) -> (usize, usize) {
    let h = w / ASPECT;
    match preset {
        Preset::DockRight => {
            let per_col = (((area.h * 0.85 - SAFE_TOP.min(area.h * 0.1)) + GAP) / (h + GAP))
                .floor()
                .max(1.0) as usize;
            let rows = per_col.min(n);
            (n.div_ceil(rows), rows)
        }
        Preset::DockBottom => {
            let per_row = ((area.w * 0.9 + GAP) / (w + GAP)).floor().max(1.0) as usize;
            let cols = per_row.min(n);
            (cols, n.div_ceil(cols))
        }
        Preset::Grid => {
            let cols = (n as f32).sqrt().ceil() as usize;
            (cols, n.div_ceil(cols))
        }
    }
}

fn block_size(cols: usize, rows: usize, w: f32) -> Size {
    let h = w / ASPECT;
    Size::new(
        cols as f32 * w + (cols.saturating_sub(1)) as f32 * GAP,
        rows as f32 * h + (rows.saturating_sub(1)) as f32 * GAP,
    )
}

/// The tile width `arrange` uses: the largest in 240..=120 (step 8) whose block fits within 45 %
/// of the area width (45 % of the height for the bottom dock, whose width runs along the edge)
/// and 85 % of its height. Falls back to the minimum.
pub fn arrange_width(preset: Preset, n: usize, area: Size) -> f32 {
    let mut w = 240.0;
    while w >= MIN_W {
        let (cols, rows) = grid_for(preset, n.max(1), w, area);
        let b = block_size(cols, rows, w);
        let fits = match preset {
            Preset::DockBottom => b.h <= area.h * 0.45 && b.w <= area.w * 0.9,
            _ => b.w <= area.w * 0.45 && b.h <= area.h * 0.85,
        };
        if fits {
            return w;
        }
        w -= 8.0;
    }
    MIN_W
}

/// Rectangles for `n` tiles in `preset`, in tile order. Docks hug the area edge at the inset;
/// the right dock starts below the title strip, the bottom dock sits above the transport.
pub fn arrange(preset: Preset, n: usize, area: Size) -> Vec<Rect> {
    if n == 0 {
        return Vec::new();
    }
    let w = arrange_width(preset, n, area);
    let h = w / ASPECT;
    let (cols, rows) = grid_for(preset, n, w, area);
    let block = block_size(cols, rows, w);
    let top_limit = SAFE_TOP.min(area.h * 0.1);
    let bottom_limit = SAFE_BOTTOM.min(area.h * 0.25);
    let (ox, oy) = match preset {
        Preset::DockRight => (
            area.w - INSET - block.w,
            top_limit.max(INSET).min(area.h - INSET - block.h),
        ),
        Preset::DockBottom => ((area.w - block.w) / 2.0, area.h - bottom_limit - block.h),
        Preset::Grid => (
            area.w - INSET - block.w,
            (area.h - bottom_limit - block.h).max(top_limit),
        ),
    };
    (0..n)
        .map(|i| {
            let (c, r) = match preset {
                // Fill columns top to bottom, starting at the right edge.
                Preset::DockRight => (cols - 1 - i / rows, i % rows),
                _ => (i % cols, i / cols),
            };
            clamp(
                Rect::new(ox + c as f32 * (w + GAP), oy + r as f32 * (h + GAP), w, h),
                area,
            )
        })
        .collect()
}

/// The first spot of width `w` (scanning from the top right, 16 px steps) that overlaps nothing.
fn free_spot(taken: &[Rect], usable: Size, w: f32) -> Option<Rect> {
    let h = w / ASPECT;
    let mut y = SAFE_TOP.min(usable.h * 0.1).max(INSET);
    while y + h <= usable.h - INSET {
        let mut x = usable.w - INSET - w;
        while x >= INSET {
            let r = Rect::new(x, y, w, h);
            if !taken.iter().any(|t| t.inflate(GAP / 2.0).intersects(&r)) {
                return Some(r);
            }
            x -= 16.0;
        }
        y += 16.0;
    }
    None
}

/// Default width of a new tile for a room of `n` tiles.
pub fn default_width(n: usize) -> f32 {
    if n <= 4 { 224.0 } else { 160.0 }
}

/// Avatar chip rectangles (voice-only mode and camera-off participants): one column at the left
/// edge below the title strip.
pub fn chip_rects(n: usize, area: Size) -> Vec<Rect> {
    let top = SAFE_TOP.min(area.h * 0.1) + 8.0;
    (0..n)
        .map(|i| {
            Rect::new(
                INSET,
                (top + i as f32 * (CHIP_H + 6.0)).min((area.h - CHIP_H).max(0.0)),
                CHIP_W,
                CHIP_H,
            )
        })
        .collect()
}

// ---- tile set ------------------------------------------------------------------------------

/// Participant id as used by the tile set.
pub type TileId = u8;

/// All tiles of a room: normalised positions, z-order (last is on top), spotlight and preset.
#[derive(Debug, Clone, Default)]
pub struct TileSet {
    rects: HashMap<TileId, NRect>,
    /// Bottom to top.
    order: Vec<TileId>,
    spotlight: Option<(TileId, NRect)>,
    /// Where tiles that went away (camera off, left the room) were, so they come back to the
    /// same place within the session.
    memory: HashMap<TileId, NRect>,
    pub preset: Preset,
}

impl TileSet {
    pub fn new(preset: Preset) -> Self {
        Self {
            preset,
            ..Self::default()
        }
    }

    pub fn contains(&self, id: TileId) -> bool {
        self.rects.contains_key(&id)
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    pub fn spotlighted(&self) -> Option<TileId> {
        self.spotlight.map(|s| s.0)
    }

    /// Make the set match `ids`: add missing tiles at the default arrangement slot, drop tiles
    /// that are gone. The first id (the self view by convention) starts lowest.
    #[cfg(test)]
    pub fn sync(&mut self, ids: &[TileId], area: Size) {
        self.sync_in(ids, area, area);
    }

    /// Like [`sync`](Self::sync) with new tiles placed inside `usable` (the area minus a docked
    /// panel), so default placement does not cover it.
    pub fn sync_in(&mut self, ids: &[TileId], area: Size, usable: Size) {
        self.order.retain(|id| ids.contains(id));
        let gone: Vec<TileId> = self
            .rects
            .keys()
            .copied()
            .filter(|id| !ids.contains(id))
            .collect();
        for id in gone {
            if let Some(r) = self.rects.remove(&id) {
                // A spotlighted tile is remembered at its normal size.
                let r = match self.spotlight {
                    Some((s, prev)) if s == id => prev,
                    _ => r,
                };
                self.memory.insert(id, r);
            }
        }
        if self.spotlight.is_some_and(|(id, _)| !ids.contains(&id)) {
            self.spotlight = None;
        }
        let missing: Vec<TileId> = ids
            .iter()
            .copied()
            .filter(|id| !self.rects.contains_key(id))
            .collect();
        if missing.is_empty() {
            return;
        }
        let slots = arrange(self.preset, ids.len(), usable);
        let w = default_width(ids.len()).min(slots.first().map_or(MIN_W, |r| r.w).max(MIN_W));
        for id in missing {
            let index = ids.iter().position(|x| *x == id).unwrap_or(0);
            if let Some(old) = self.memory.remove(&id) {
                self.rects.insert(id, old);
                if index == 0 {
                    self.order.insert(0, id);
                } else {
                    self.order.push(id);
                }
                continue;
            }
            // The first arrangement slot nobody sits on; else cascade from the topmost tile.
            let taken: Vec<Rect> = self.rects(area).into_iter().map(|(_, r)| r).collect();
            let mut r = slots
                .iter()
                .copied()
                .find(|slot| !taken.iter().any(|t| t.intersects(slot)))
                .or_else(|| free_spot(&taken, usable, w))
                .or_else(|| {
                    taken
                        .last()
                        .map(|t| Rect::new(t.x - 24.0, t.y + 24.0, t.w, t.h))
                })
                .or_else(|| slots.get(index).copied())
                .unwrap_or_default();
            r.w = w.max(r.w.min(w));
            let r = Rect::tile(r.x, r.y, r.w);
            self.rects.insert(id, NRect::from_px(clamp(r, area), area));
            // New tiles go on top, except the self view which stays at the bottom.
            if index == 0 {
                self.order.insert(0, id);
            } else {
                self.order.push(id);
            }
        }
    }

    /// Tiles and normalised rectangles, bottom to top (what the widget lays out).
    pub fn norm_rects(&self) -> Vec<(TileId, NRect)> {
        self.order
            .iter()
            .filter_map(|id| self.rects.get(id).map(|n| (*id, *n)))
            .collect()
    }

    /// Tiles and pixel rectangles, bottom to top.
    pub fn rects(&self, area: Size) -> Vec<(TileId, Rect)> {
        self.order
            .iter()
            .filter_map(|id| self.rects.get(id).map(|n| (*id, clamp(n.px(area), area))))
            .collect()
    }

    pub fn rect(&self, id: TileId, area: Size) -> Option<Rect> {
        self.rects.get(&id).map(|n| clamp(n.px(area), area))
    }

    pub fn raise(&mut self, id: TileId) {
        if let Some(i) = self.order.iter().position(|x| *x == id) {
            let v = self.order.remove(i);
            self.order.push(v);
        }
    }

    #[cfg(test)]
    pub fn top(&self) -> Option<TileId> {
        self.order.last().copied()
    }

    /// Order for keyboard focus cycling: stable by id.
    pub fn next_after(&self, id: Option<TileId>) -> Option<TileId> {
        let mut ids: Vec<TileId> = self.order.clone();
        ids.sort_unstable();
        match id.and_then(|c| ids.iter().position(|x| *x == c)) {
            Some(i) => ids.get((i + 1) % ids.len()).copied(),
            None => ids.first().copied(),
        }
    }

    pub fn set_rect(&mut self, id: TileId, r: Rect, area: Size) {
        if self.rects.contains_key(&id) {
            self.rects.insert(id, NRect::from_px(clamp(r, area), area));
        }
    }

    /// Move by a keyboard step.
    pub fn nudge(&mut self, id: TileId, dx: f32, dy: f32, area: Size) {
        if let Some(r) = self.rect(id, area) {
            let moved = Rect::new(r.x + dx, r.y + dy, r.w, r.h);
            self.set_rect(id, moved, area);
        }
    }

    /// Grow or shrink by `dw` logical pixels of width around the centre.
    pub fn resize_by(&mut self, id: TileId, dw: f32, area: Size) {
        if let Some(r) = self.rect(id, area) {
            let w = (r.w + dw).clamp(MIN_W, max_width(area));
            let h = w / ASPECT;
            let c = Point::new(r.x + r.w / 2.0, r.y + r.h / 2.0);
            self.set_rect(id, Rect::new(c.x - w / 2.0, c.y - h / 2.0, w, h), area);
        }
    }

    /// Toggle the spotlight: the tile takes 70 % of the area width, centred; again restores it.
    pub fn toggle_spotlight(&mut self, id: TileId, area: Size) {
        if let Some((spot, prev)) = self.spotlight.take() {
            if let Some(slot) = self.rects.get_mut(&spot) {
                *slot = prev;
            }
            if spot == id {
                return;
            }
        }
        let Some(prev) = self.rects.get(&id).copied() else {
            return;
        };
        let w = (area.w * SPOTLIGHT_FRAC)
            .min(area.h * 0.85 * ASPECT)
            .max(MIN_W);
        let r = Rect::tile((area.w - w) / 2.0, (area.h - w / ASPECT) / 2.0, w);
        self.rects.insert(id, NRect::from_px(r, area));
        self.spotlight = Some((id, prev));
        self.raise(id);
    }

    /// Re-run the arrangement. `preset` is applied when given, else the current one.
    #[cfg_attr(not(any(debug_assertions, test)), allow(dead_code))]
    pub fn arrange(&mut self, preset: Option<Preset>, area: Size) {
        self.arrange_in(preset, area, area);
    }

    /// Arrange inside `usable` (the area minus a docked panel).
    pub fn arrange_in(&mut self, preset: Option<Preset>, area: Size, usable: Size) {
        if let Some(p) = preset {
            self.preset = p;
        }
        self.spotlight = None;
        // Arrange in stacking order so the topmost tiles take the first slots.
        let ids: Vec<TileId> = self.order.iter().rev().copied().collect();
        for (id, r) in ids.iter().zip(arrange(self.preset, ids.len(), usable)) {
            self.rects.insert(*id, NRect::from_px(r, area));
        }
    }

    pub fn reset_position(&mut self, id: TileId, area: Size) {
        let n = self.len();
        let slots = arrange(self.preset, n, area);
        let index = self.order.iter().position(|x| *x == id).unwrap_or(0);
        if let Some(r) = slots.get(index) {
            self.rects.insert(id, NRect::from_px(*r, area));
        }
    }

    #[cfg(test)]
    /// Topmost tile hit by `p`, with what the point does there.
    pub fn hit_test(
        &self,
        area: Size,
        p: Point,
        more_visible: impl Fn(TileId) -> bool,
    ) -> Option<(TileId, Hit)> {
        self.rects(area)
            .into_iter()
            .rev()
            .find_map(|(id, r)| hit(r, p, more_visible(id)).map(|h| (id, h)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREAS: [(f32, f32); 6] = [
        (800.0, 450.0),
        (1100.0, 650.0),
        (1280.0, 720.0),
        (1920.0, 1080.0),
        (2560.0, 1440.0),
        (900.0, 700.0),
    ];

    fn inside(r: &Rect, a: Size) -> bool {
        r.x >= -0.5 && r.y >= -0.5 && r.right() <= a.w + 0.5 && r.bottom() <= a.h + 0.5
    }

    #[test]
    fn clamp_enforces_size_and_keeps_tile_reachable() {
        let a = Size::new(1000.0, 600.0);
        let tiny = clamp(Rect::tile(10.0, 10.0, 50.0), a);
        assert_eq!(tiny.w, MIN_W);
        let huge = clamp(Rect::tile(10.0, 10.0, 5000.0), a);
        assert!(huge.w <= 600.0 + 0.01);
        let far = clamp(Rect::tile(5000.0, 5000.0, 200.0), a);
        assert!(far.x <= a.w - 50.0 && far.y <= a.h - 40.0);
        let gone = clamp(Rect::tile(-5000.0, -5000.0, 200.0), a);
        assert!(gone.right() >= 50.0 && gone.bottom() >= 40.0);
    }

    #[test]
    fn clamp_is_idempotent() {
        let a = Size::new(1000.0, 600.0);
        for r in [
            Rect::tile(-300.0, 900.0, 200.0),
            Rect::tile(3.0, 5.0, 10.0),
            Rect::tile(900.0, 500.0, 700.0),
        ] {
            let once = clamp(r, a);
            assert_eq!(clamp(once, a), once);
        }
    }

    #[test]
    fn snaps_to_area_edges_with_inset() {
        let a = Size::new(1000.0, 600.0);
        let r = Rect::tile(20.0, 25.0, 200.0);
        let s = snap(r, a, &[], false);
        assert_eq!((s.rect.x, s.rect.y), (INSET, INSET));
        let r = Rect::tile(1000.0 - 200.0 - 20.0, 600.0 - 112.5 - 14.0, 200.0);
        let s = snap(r, a, &[], false);
        assert!((s.rect.right() - (a.w - INSET)).abs() < 0.01);
        assert!((s.rect.bottom() - (a.h - INSET)).abs() < 0.01);
    }

    #[test]
    fn snaps_to_other_tiles_with_gap() {
        let a = Size::new(1000.0, 600.0);
        let other = Rect::tile(300.0, 200.0, 200.0);
        let r = Rect::tile(other.right() + GAP + 7.0, 330.0, 200.0);
        let s = snap(r, a, &[other], false);
        assert!((s.rect.x - (other.right() + GAP)).abs() < 0.01);
        // 330 is not within range of anything vertical here except flush edges.
        let r = Rect::tile(550.0, other.bottom() + GAP - 9.0, 200.0);
        let s = snap(r, a, &[other], false);
        assert!((s.rect.y - (other.bottom() + GAP)).abs() < 0.01);
    }

    #[test]
    fn centre_guides_and_alt_disable() {
        let a = Size::new(1000.0, 600.0);
        let r = Rect::tile(400.0 - 5.0, 100.0, 200.0);
        let s = snap(r, a, &[], false);
        assert!((s.rect.x - 400.0).abs() < 0.01);
        assert_eq!(s.guides.len(), 1);
        assert!(s.guides[0].vertical);
        let off = snap(r, a, &[], true);
        assert_eq!(off.rect, r);
        assert!(off.guides.is_empty());
    }

    #[test]
    fn snap_is_idempotent() {
        let a = Size::new(1000.0, 600.0);
        let others = [
            Rect::tile(300.0, 200.0, 200.0),
            Rect::tile(700.0, 50.0, 160.0),
        ];
        let mut x = 0.0;
        while x < 900.0 {
            let r = Rect::tile(x, 180.0 + x / 10.0, 180.0);
            let once = snap(r, a, &others, false).rect;
            let twice = snap(once, a, &others, false).rect;
            assert!(
                (once.x - twice.x).abs() < 0.01 && (once.y - twice.y).abs() < 0.01,
                "x={x}: {once:?} vs {twice:?}"
            );
            x += 7.3;
        }
    }

    #[test]
    fn hit_zones() {
        let r = Rect::tile(100.0, 100.0, 224.0);
        assert_eq!(hit(r, Point::new(200.0, 160.0), true), Some(Hit::Move));
        assert_eq!(hit(r, Point::new(50.0, 50.0), true), None);
        // Corners are 12 px, edges 8 px (4 px inside the border).
        assert_eq!(
            hit(r, Point::new(101.0, 101.0), false),
            Some(Hit::Resize(Edge::NW))
        );
        assert_eq!(
            hit(r, Point::new(r.right() - 1.0, r.bottom() - 1.0), false),
            Some(Hit::Resize(Edge::SE))
        );
        assert_eq!(
            hit(r, Point::new(101.0, 160.0), true),
            Some(Hit::Resize(Edge::W))
        );
        assert_eq!(
            hit(r, Point::new(200.0, 101.0), true),
            Some(Hit::Resize(Edge::N))
        );
        assert_eq!(
            hit(r, Point::new(200.0, r.bottom() - 1.0), true),
            Some(Hit::Resize(Edge::S))
        );
        // 4 px outside still grabs the edge.
        assert_eq!(
            hit(r, Point::new(r.right() + 3.0, 160.0), true),
            Some(Hit::Resize(Edge::E))
        );
        // The more button wins over the corner zone it overlaps.
        let m = more_rect(r);
        let c = Point::new(m.x + 12.0, m.y + 12.0);
        assert_eq!(hit(r, c, true), Some(Hit::More));
        assert_eq!(hit(r, c, false), Some(Hit::Move));
    }

    #[test]
    fn resize_keeps_aspect_and_anchor() {
        let a = Size::new(1200.0, 700.0);
        let r = Rect::tile(400.0, 300.0, 200.0);
        let se = resize(
            r,
            Edge::SE,
            Point::new(r.right() + 100.0, r.bottom() + 5.0),
            a,
        );
        assert!((se.w / se.h - ASPECT).abs() < 0.001);
        assert_eq!((se.x, se.y), (r.x, r.y));
        assert!((se.w - 300.0).abs() < 0.01);
        let nw = resize(r, Edge::NW, Point::new(r.x - 40.0, r.y - 5.0), a);
        assert!((nw.right() - r.right()).abs() < 0.01 && (nw.bottom() - r.bottom()).abs() < 0.01);
        let e = resize(r, Edge::E, Point::new(r.right() + 60.0, 0.0), a);
        assert!((e.y + e.h / 2.0 - (r.y + r.h / 2.0)).abs() < 0.01);
        let small = resize(r, Edge::SE, Point::new(r.x + 10.0, r.y + 10.0), a);
        assert_eq!(small.w, MIN_W);
        let big = resize(r, Edge::E, Point::new(5000.0, 0.0), a);
        assert!(big.w <= a.w * MAX_FRAC + 0.01);
    }

    #[test]
    fn arrange_fits_without_overlap_for_2_to_8() {
        for (w, h) in AREAS {
            let a = Size::new(w, h);
            for preset in [Preset::DockRight, Preset::DockBottom, Preset::Grid] {
                for n in 1..=8usize {
                    let rects = arrange(preset, n, a);
                    assert_eq!(rects.len(), n);
                    for (i, r) in rects.iter().enumerate() {
                        assert!(inside(r, a), "{preset:?} n={n} {w}x{h}: {r:?} outside");
                        assert!((r.w / r.h - ASPECT).abs() < 0.001);
                        assert!(r.w >= MIN_W - 0.01 && r.w <= 240.0 + 0.01);
                        for o in &rects[i + 1..] {
                            assert!(!r.intersects(o), "{preset:?} n={n} {w}x{h}: overlap");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn arrange_width_shrinks_with_more_tiles() {
        let a = Size::new(1100.0, 650.0);
        let w2 = arrange_width(Preset::DockRight, 2, a);
        let w8 = arrange_width(Preset::DockRight, 8, a);
        assert!(w2 >= w8);
        assert_eq!(w2, 240.0);
        assert!(w8 >= MIN_W);
        // Width is on the 8 px ladder.
        assert_eq!(((240.0 - w8) / 8.0).fract(), 0.0);
    }

    #[test]
    fn arrange_respects_the_45_percent_rule() {
        for (w, h) in AREAS {
            let a = Size::new(w, h);
            for n in 1..=8usize {
                let width = arrange_width(Preset::DockRight, n, a);
                if width > MIN_W {
                    let (cols, rows) = grid_for(Preset::DockRight, n, width, a);
                    let b = block_size(cols, rows, width);
                    assert!(b.w <= w * 0.45 + 0.01 && b.h <= h * 0.85 + 0.01);
                }
            }
        }
    }

    #[test]
    fn normalised_positions_survive_area_resize() {
        let a = Size::new(1000.0, 600.0);
        let r = Rect::tile(300.0, 120.0, 200.0);
        let n = NRect::from_px(r, a);
        let back = n.px(a);
        assert!((back.x - r.x).abs() < 0.01 && (back.w - r.w).abs() < 0.01);
        let bigger = n.px(Size::new(2000.0, 1200.0));
        assert!((bigger.x - 600.0).abs() < 0.01 && (bigger.y - 240.0).abs() < 0.01);
    }

    #[test]
    fn set_sync_places_new_tiles_and_drops_old_ones() {
        let a = Size::new(1100.0, 650.0);
        let mut set = TileSet::new(Preset::DockRight);
        set.sync(&[0, 1, 2, 3], a);
        assert_eq!(set.len(), 4);
        let rects = set.rects(a);
        for (i, (_, r)) in rects.iter().enumerate() {
            assert!(inside(r, a));
            for (_, o) in &rects[i + 1..] {
                assert!(!r.intersects(o));
            }
        }
        // Self view (first id) is lowest.
        assert_eq!(rects[0].0, 0);
        set.sync(&[0, 2], a);
        assert_eq!(set.len(), 2);
        assert!(!set.contains(1));
        // A moved tile keeps its place when another joins.
        set.set_rect(2, Rect::tile(100.0, 100.0, 200.0), a);
        let before = set.rect(2, a).unwrap();
        set.sync(&[0, 2, 5], a);
        assert_eq!(set.rect(2, a).unwrap(), before);
    }

    #[test]
    fn tiles_return_to_their_place_after_leaving() {
        let a = Size::new(1100.0, 650.0);
        let mut set = TileSet::new(Preset::DockRight);
        set.sync(&[0, 1, 2], a);
        set.set_rect(2, Rect::tile(333.0, 222.0, 200.0), a);
        let before = set.rect(2, a).unwrap();
        set.sync(&[0, 1], a);
        assert!(!set.contains(2));
        set.sync(&[0, 1, 2], a);
        let after = set.rect(2, a).unwrap();
        assert!((after.x - before.x).abs() < 0.01 && (after.y - before.y).abs() < 0.01);
    }

    #[test]
    fn z_order_follows_focus() {
        let a = Size::new(1100.0, 650.0);
        let mut set = TileSet::new(Preset::DockRight);
        set.sync(&[0, 1, 2], a);
        assert_eq!(set.top(), Some(2));
        set.raise(0);
        assert_eq!(set.top(), Some(0));
        let order: Vec<_> = set.rects(a).iter().map(|x| x.0).collect();
        assert_eq!(order, vec![1, 2, 0]);
    }

    #[test]
    fn hit_test_prefers_the_topmost_tile() {
        let a = Size::new(1100.0, 650.0);
        let mut set = TileSet::new(Preset::DockRight);
        set.sync(&[0, 1], a);
        set.set_rect(0, Rect::tile(200.0, 200.0, 240.0), a);
        set.set_rect(1, Rect::tile(260.0, 220.0, 240.0), a);
        let p = Point::new(300.0, 260.0);
        assert_eq!(set.hit_test(a, p, |_| false).map(|h| h.0), Some(1));
        set.raise(0);
        assert_eq!(set.hit_test(a, p, |_| false).map(|h| h.0), Some(0));
        assert_eq!(set.hit_test(a, Point::new(5.0, 5.0), |_| false), None);
    }

    #[test]
    fn keyboard_nudge_and_resize_steps() {
        let a = Size::new(1100.0, 650.0);
        let mut set = TileSet::new(Preset::DockRight);
        set.sync(&[0], a);
        set.set_rect(0, Rect::tile(300.0, 300.0, 200.0), a);
        set.nudge(0, NUDGE, 0.0, a);
        assert!((set.rect(0, a).unwrap().x - 316.0).abs() < 0.01);
        set.nudge(0, 0.0, -NUDGE_BIG, a);
        assert!((set.rect(0, a).unwrap().y - 236.0).abs() < 0.01);
        set.resize_by(0, 40.0, a);
        assert!((set.rect(0, a).unwrap().w - 240.0).abs() < 0.01);
        set.resize_by(0, -1000.0, a);
        assert_eq!(set.rect(0, a).unwrap().w, MIN_W);
        // Nudging far off screen is clamped so the tile stays reachable.
        for _ in 0..200 {
            set.nudge(0, NUDGE_BIG, 0.0, a);
        }
        assert!(set.rect(0, a).unwrap().x < a.w);
    }

    #[test]
    fn spotlight_toggles_and_restores() {
        let a = Size::new(1100.0, 650.0);
        let mut set = TileSet::new(Preset::DockRight);
        set.sync(&[0, 1], a);
        let before = set.rect(1, a).unwrap();
        set.toggle_spotlight(1, a);
        let spot = set.rect(1, a).unwrap();
        assert!(spot.w > before.w * 2.0 && spot.w <= a.w * SPOTLIGHT_FRAC + 0.5);
        assert_eq!(set.spotlighted(), Some(1));
        set.toggle_spotlight(1, a);
        assert_eq!(set.spotlighted(), None);
        let after = set.rect(1, a).unwrap();
        assert!((after.x - before.x).abs() < 0.5 && (after.w - before.w).abs() < 0.5);
    }

    #[test]
    fn arrange_cycles_presets_and_reapplies() {
        let a = Size::new(1100.0, 650.0);
        let mut set = TileSet::new(Preset::DockRight);
        set.sync(&[0, 1, 2, 3, 4], a);
        set.arrange(Some(Preset::DockBottom), a);
        assert_eq!(set.preset, Preset::DockBottom);
        let rects = set.rects(a);
        let max_y = rects.iter().map(|r| r.1.bottom()).fold(0.0, f32::max);
        assert!(max_y > a.h * 0.6, "bottom dock hugs the bottom");
        assert_eq!(Preset::Grid.next(), Preset::DockRight);
        assert_eq!(Preset::from_id("grid"), Some(Preset::Grid));
    }

    #[test]
    fn new_tiles_take_a_free_slot_and_respect_a_docked_panel() {
        let a = Size::new(1100.0, 650.0);
        let usable = Size::new(780.0, 650.0);
        let mut set = TileSet::new(Preset::DockRight);
        set.sync_in(&[1, 2, 3], a, usable);
        for (_, r) in set.rects(a) {
            assert!(r.right() <= usable.w + 0.5, "{r:?} covers the panel");
        }
        // A tile joining later never lands on top of an existing one.
        set.sync_in(&[0, 1, 2, 3], a, usable);
        let rects = set.rects(a);
        for (i, (_, r)) in rects.iter().enumerate() {
            for (_, o) in &rects[i + 1..] {
                assert!(!r.intersects(o), "{r:?} overlaps {o:?}");
            }
        }
    }

    #[test]
    fn chips_stack_in_a_column() {
        let a = Size::new(1100.0, 650.0);
        let chips = chip_rects(8, a);
        assert_eq!(chips.len(), 8);
        for (i, c) in chips.iter().enumerate() {
            assert!(inside(c, a));
            for o in &chips[i + 1..] {
                assert!(!c.intersects(o));
            }
        }
    }

    #[test]
    fn next_after_cycles_ids() {
        let a = Size::new(1100.0, 650.0);
        let mut set = TileSet::new(Preset::DockRight);
        set.sync(&[0, 1, 2], a);
        assert_eq!(set.next_after(None), Some(0));
        assert_eq!(set.next_after(Some(0)), Some(1));
        assert_eq!(set.next_after(Some(2)), Some(0));
    }
}
