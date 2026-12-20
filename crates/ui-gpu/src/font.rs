//! Monospace ASCII fast path: glyphs are rasterized once, then cached as
//! ready-to-copy cell tiles per (byte, fg, bg). Non-ASCII shaping and font
//! fallback stay on the deferred worker (KW-11).

use crate::canvas::blend;
use crate::shaping::{Rasterizer, Tile, TileKey};
use std::collections::HashMap;

/// System monospace fonts, first found wins: (path, index in collection).
const CANDIDATES: &[(&str, u32, &str)] = &[
    (r"C:\Windows\Fonts\CascadiaMono.ttf", 0, "Cascadia Mono"),
    (r"C:\Windows\Fonts\consola.ttf", 0, "Consolas"),
    ("/System/Library/Fonts/SFNSMono.ttf", 0, "SF Mono"),
    ("/System/Library/Fonts/Menlo.ttc", 0, "Menlo"),
    ("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf", 0, "DejaVu Sans Mono"),
    ("/usr/share/fonts/dejavu-sans-mono-fonts/DejaVuSansMono.ttf", 0, "DejaVu Sans Mono"),
    ("/usr/share/fonts/TTF/DejaVuSansMono.ttf", 0, "DejaVu Sans Mono"),
    ("/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf", 0, "Liberation Mono"),
    ("/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf", 0, "Noto Sans Mono"),
];

const CODE_LIGATURES: [&[u8; 2]; 9] = [b"->", b"=>", b"==", b"!=", b"<=", b">=", b"::", b"&&", b"||"];

const fn build_ligature_luts() -> ([u16; 256], [u16; 256]) {
    let mut first = [0u16; 256];
    let mut second = [0u16; 256];
    let mut i = 0;
    while i < CODE_LIGATURES.len() {
        let bit = 1u16 << i;
        first[CODE_LIGATURES[i][0] as usize] |= bit;
        second[CODE_LIGATURES[i][1] as usize] |= bit;
        i += 1;
    }
    (first, second)
}

const LIGATURE_FIRST_LUT: [u16; 256] = build_ligature_luts().0;
const LIGATURE_SECOND_LUT: [u16; 256] = build_ligature_luts().1;

const ASCII_TILE_LIMIT: usize = 4096;
const UNICODE_CACHE_BYTES: usize = 8 * 1024 * 1024;

fn evict_oldest_entries<K: Clone + Eq + std::hash::Hash, V>(map: &mut HashMap<K, (u64, V)>, remove_count: usize) {
    if remove_count == 0 || map.is_empty() {
        return;
    }
    let count = remove_count.min(map.len());
    let mut order: Vec<(u64, K)> = map.iter().map(|(k, (stamp, _))| (*stamp, k.clone())).collect();
    if count < order.len() {
        order.select_nth_unstable_by_key(count - 1, |&(stamp, _)| stamp);
    }
    for (_, key) in order.into_iter().take(count) {
        map.remove(&key);
    }
}

fn shape_code_pair(
    context: &mut swash::shape::ShapeContext,
    font: swash::FontRef<'_>,
    px: f32,
    pair: &str,
    enabled: u16,
) -> Vec<swash::GlyphId> {
    use swash::shape::Direction;
    use swash::text::{
        Codepoint, Script,
        cluster::{CharCluster, Parser, Token},
    };
    let mut shaper = context
        .builder(font)
        .script(Script::Latin)
        .direction(Direction::LeftToRight)
        .size(px)
        .features([("liga", enabled), ("calt", enabled), ("dlig", enabled)])
        .build();
    let mut parser = Parser::new(
        Script::Latin,
        pair.char_indices().map(|(i, ch)| Token {
            ch,
            offset: i as u32,
            len: ch.len_utf8() as u8,
            info: ch.properties().into(),
            data: 0,
        }),
    );
    let mut cluster = CharCluster::new();
    while parser.next(&mut cluster) {
        cluster.map(|ch| font.charmap().map(ch));
        shaper.add_cluster(&cluster);
    }
    let mut glyphs = Vec::with_capacity(2);
    shaper.shape_with(|cluster| {
        for g in cluster.glyphs {
            glyphs.push(g.id);
        }
    });
    glyphs
}

const LIGATURE_UNPROBED: u16 = 1u16 << 15;

fn system_fontdb() -> &'static fontdb::Database {
    static DB: std::sync::OnceLock<fontdb::Database> = std::sync::OnceLock::new();
    DB.get_or_init(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        db
    })
}

fn cached_code_ligatures(face: &UiFace, px: f32) -> u16 {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<(swash::CacheKey, u32), u16>>> =
        std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let key = (face.key, px.to_bits());
    if let Ok(guard) = cache.lock()
        && let Some(&mask) = guard.get(&key)
    {
        return mask;
    }
    let mask = probe_code_ligatures(face.font(), px);
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 64 {
            guard.clear();
        }
        guard.insert(key, mask);
    }
    mask
}

/// Probes whether the primary font face actually substitutes glyphs for each
/// of `CODE_LIGATURES` when ligature features are enabled, so non-ligature
/// monospace fonts (e.g. Consolas) stay on the ASCII fast path.
fn probe_code_ligatures(font: swash::FontRef<'_>, px: f32) -> u16 {
    let mut context = swash::shape::ShapeContext::new();
    let mut mask = 0u16;
    for (i, pair) in CODE_LIGATURES.iter().enumerate() {
        let Ok(text) = std::str::from_utf8(*pair) else { continue };
        let on = shape_code_pair(&mut context, font, px, text, 1);
        let off = shape_code_pair(&mut context, font, px, text, 0);
        if on != off {
            mask |= 1u16.wrapping_shl(i as u32);
        }
    }
    mask
}

pub struct Font {
    pub ligatures: bool,
    pub(crate) ligature_mask: u16,
    ligature_probe: Option<std::sync::Arc<std::sync::atomic::AtomicU16>>,
    pub cw: usize,
    pub ch: usize,
    family: String,
    glyphs: Vec<UiGlyph>,
    baseline: i32,
    tiles: HashMap<(u8, u32, u32), (u64, Vec<u32>)>,
    tile_clock: u64,
    pub px: f32,
    pub generation: u64,
    unicode: HashMap<TileKey, (u64, Vec<u32>)>,
    unicode_clock: u64,
    waiting: HashMap<TileKey, Vec<usize>>,
    sender: Option<std::sync::mpsc::SyncSender<TileKey>>,
    unicode_bytes: usize,
    pub tab_size: usize,
    retry_rows: std::collections::HashSet<usize>,
    canceled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Parsed on the font worker while the event loop creates its window. Only
/// rasterization waits for that window's actual monitor scale.
#[derive(Clone)]
struct PreparedFont {
    face: UiFace,
    family: String,
}

fn default_editor_prepared() -> Option<PreparedFont> {
    static DEFAULT: std::sync::OnceLock<Option<PreparedFont>> = std::sync::OnceLock::new();
    DEFAULT
        .get_or_init(|| {
            let (data, index, family) =
                CANDIDATES.iter().find_map(|(p, i, family)| Some((std::fs::read(p).ok()?, *i, *family)))?;
            Some(PreparedFont { face: UiFace::from_data(data, index as usize)?, family: family.into() })
        })
        .clone()
}

impl Font {
    pub fn load(px: f32) -> Option<Font> {
        let prepared = Self::prepare_default()?;
        Self::from_face(prepared.face, px, &prepared.family, true)
    }
    fn prepare_default() -> Option<PreparedFont> {
        default_editor_prepared()
    }
    pub fn startup(size: std::sync::mpsc::Receiver<f32>) -> Option<Font> {
        let prepared = Self::prepare_default()?;
        #[cfg(feature = "frame-harness")]
        crate::trace::mark("editor font parsed");
        let px = size.recv().ok()?;
        #[cfg(all(target_os = "macos", feature = "frame-harness"))]
        crate::trace::mark("editor font scale received");
        let mut font = Self::from_face(prepared.face.clone(), px, &prepared.family, false)?;
        let probe = std::sync::Arc::new(std::sync::atomic::AtomicU16::new(LIGATURE_UNPROBED));
        font.ligature_probe = Some(probe.clone());
        let canceled = font.canceled.clone();
        let face = prepared.face;
        let _ = std::thread::Builder::new().name("kwil-ligature-probe".into()).spawn(move || {
            if canceled.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            let mask = cached_code_ligatures(&face, px);
            probe.store(mask, std::sync::atomic::Ordering::Relaxed);
        });
        #[cfg(feature = "frame-harness")]
        crate::trace::mark("editor font rasterized");
        Some(font)
    }
    pub fn load_named(px: f32, family: &str) -> Option<Font> {
        if family == "monospace" {
            return Self::load(px);
        }
        let db = system_fontdb();
        let id = db.query(&fontdb::Query { families: &[fontdb::Family::Name(family)], ..Default::default() })?;
        db.with_face_data(id, |data, index| Self::from_bytes(data.to_vec(), index, px, family))?
    }
    fn from_bytes(data: Vec<u8>, index: u32, px: f32, family: &str) -> Option<Font> {
        Self::from_face(UiFace::from_data(data, index as usize)?, px, family, true)
    }
    fn from_face(face: UiFace, px: f32, family: &str, probe_ligatures: bool) -> Option<Font> {
        // Reuse chrome's on-demand scaler instead of constructing outlines for
        // every mapped glyph before the first frame. Unicode stays worker-only.
        let lm = face.font().metrics(&[]).scale(px);
        if lm.glyph_count == 0 {
            return None;
        }
        let ligature_mask = if probe_ligatures { cached_code_ligatures(&face, px) } else { 0 };
        let mut ascii = UiFont::at_pixels(face, px)?;
        let glyphs: Vec<_> = (b' '..=b'~').map(|c| ascii.glyphs.remove(&(c as char)).unwrap()).collect();
        let cw = glyphs[(b'M' - b' ') as usize].advance.round().max(1.0) as usize;
        // Swash reports descent as a positive distance below the baseline.
        let ch = (lm.ascent + lm.descent + lm.leading).ceil() as usize + 2;
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Some(Font {
            ligatures: true,
            ligature_mask,
            ligature_probe: None,
            cw,
            ch,
            family: family.into(),
            glyphs,
            baseline: lm.ascent.ceil() as i32 + 1,
            tiles: HashMap::new(),
            tile_clock: 0,
            px,
            generation: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            unicode: HashMap::new(),
            unicode_clock: 0,
            waiting: HashMap::new(),
            sender: None,
            unicode_bytes: 0,
            tab_size: 4,
            retry_rows: Default::default(),
            canceled: Default::default(),
        })
    }

    pub fn apply_preferences(&mut self, settings: &kwil_core_commands::settings::FontSettings) {
        let height = (self.px * settings.line_height).ceil().max(1.0) as usize;
        self.baseline += (height as i32 - self.ch as i32) / 2;
        self.ch = height;
        self.ligatures = settings.ligatures;
        self.tiles.clear();
    }

    pub fn shapes_ligatures(&self, text: &[u8]) -> bool {
        let mask = match &self.ligature_probe {
            Some(probe) if self.ligature_mask == 0 => {
                let probed = probe.load(std::sync::atomic::Ordering::Relaxed);
                if probed == LIGATURE_UNPROBED { 0 } else { probed }
            }
            _ => self.ligature_mask,
        };
        if !self.ligatures || mask == 0 || text.len() < 2 {
            return false;
        }
        let mut prev = LIGATURE_FIRST_LUT[text[0] as usize] & mask;
        for &byte in &text[1..] {
            if prev != 0 && (prev & LIGATURE_SECOND_LUT[byte as usize]) != 0 {
                return true;
            }
            prev = LIGATURE_FIRST_LUT[byte as usize] & mask;
        }
        false
    }

    pub fn enable_unicode(&mut self, _family: String, ready: impl Fn(Tile, u64) + Send + 'static) {
        // The retained font can differ from a failed configured-family request.
        // Always shape combining clusters with the actual surviving primary face.
        let family = self.family.clone();
        let ligatures = self.ligatures;
        if self.sender.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::sync_channel::<TileKey>(256);
        let (px, cw, ch, baseline, generation) = (self.px, self.cw, self.ch, self.baseline, self.generation);
        self.sender = Some(tx);
        let canceled = self.canceled.clone();
        std::thread::spawn(move || {
            // Discovery is lazy even on this worker: ASCII-only files never scan fonts.
            let mut raster = None;
            for key in rx {
                if canceled.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let raster = raster.get_or_insert_with(|| {
                    let mut raster = Rasterizer::new(&family, px, cw, ch, baseline);
                    raster.ligatures = ligatures;
                    raster
                });
                ready(raster.rasterize(key), generation);
            }
        });
    }
    pub fn tab_size(&self) -> usize {
        self.tab_size
    }
    pub fn invalidate_rows(&mut self) {
        for rows in self.waiting.values_mut() {
            rows.clear();
        }
        self.retry_rows.clear();
    }
    pub fn scroll_rows(&mut self, delta: i64, visible: usize) {
        for rows in self.waiting.values_mut() {
            move_rows(rows, delta, self.ch, visible);
        }
        let mut retry = self.retry_rows.drain().collect();
        move_rows(&mut retry, delta, self.ch, visible);
        self.retry_rows.extend(retry);
    }
    #[cfg(feature = "frame-harness")]
    pub fn pending_glyphs(&self) -> usize {
        self.waiting.len() + self.retry_rows.len()
    }
    #[cfg(feature = "frame-harness")]
    pub fn unicode_enabled(&self) -> bool {
        self.sender.is_some()
    }
    fn evict_unicode_to_bytes(&mut self, target_bytes: usize) {
        if self.unicode_bytes <= target_bytes || self.unicode.is_empty() {
            return;
        }
        let mut order: Vec<(u64, TileKey)> = self.unicode.iter().map(|(k, (stamp, _))| (*stamp, k.clone())).collect();
        order.sort_unstable_by_key(|&(stamp, _)| stamp);
        for (_, key) in order {
            if self.unicode_bytes <= target_bytes {
                break;
            }
            if let Some((_, pixels)) = self.unicode.remove(&key) {
                self.unicode_bytes = self.unicode_bytes.saturating_sub(pixels.len() * 4);
            }
        }
    }

    pub fn accept(&mut self, tile: Tile) -> Vec<usize> {
        let mut rows = self.waiting.remove(&tile.key).unwrap_or_default();
        rows.extend(self.retry_rows.drain());
        let bytes = tile.pixels.len() * 4;
        if let Some((_, old)) = self.unicode.remove(&tile.key) {
            self.unicode_bytes = self.unicode_bytes.saturating_sub(old.len() * 4);
        }
        if bytes > UNICODE_CACHE_BYTES {
            return rows;
        }
        if self.unicode_bytes + bytes > UNICODE_CACHE_BYTES {
            let target = (UNICODE_CACHE_BYTES * 3 / 4).min(UNICODE_CACHE_BYTES - bytes);
            self.evict_unicode_to_bytes(target);
        }
        self.unicode_clock = self.unicode_clock.wrapping_add(1);
        self.unicode_bytes += bytes;
        self.unicode.insert(tile.key, (self.unicode_clock, tile.pixels));
        rows
    }
    pub fn unicode_tile(&mut self, key: TileKey, y: usize) -> Option<&[u32]> {
        if self.unicode.contains_key(&key) {
            self.unicode_clock = self.unicode_clock.wrapping_add(1);
            let entry = self.unicode.get_mut(&key).unwrap();
            entry.0 = self.unicode_clock;
            return Some(entry.1.as_slice());
        }
        if let Some(rows) = self.waiting.get_mut(&key) {
            if !rows.contains(&y) {
                rows.push(y);
            }
        } else if let Some(tx) = &self.sender {
            if tx.try_send(key.clone()).is_ok() {
                self.waiting.insert(key, vec![y]);
            } else {
                self.retry_rows.insert(y);
            }
        }
        None
    }

    pub fn tile(&mut self, c: u8, fg: u32, bg: u32) -> &[u32] {
        let c = if (32..127).contains(&c) { c } else { b'?' };
        let key = (c, fg, bg);
        if self.tiles.contains_key(&key) {
            self.tile_clock = self.tile_clock.wrapping_add(1);
            let entry = self.tiles.get_mut(&key).unwrap();
            entry.0 = self.tile_clock;
            return &entry.1;
        }
        if self.tiles.len() >= ASCII_TILE_LIMIT {
            evict_oldest_entries(&mut self.tiles, ASCII_TILE_LIMIT / 4);
        }
        let (cw, ch, baseline) = (self.cw, self.ch, self.baseline);
        let glyph = &self.glyphs[(c - 32) as usize];
        let mut t = vec![bg; cw * ch];
        let top = baseline - glyph.top;
        for gy in 0..glyph.height {
            for gx in 0..glyph.width {
                let (x, y) = (glyph.left + gx as i32, top + gy as i32);
                if x >= 0 && y >= 0 && (x as usize) < cw && (y as usize) < ch {
                    let pixel = gy * glyph.width + gx;
                    let alpha = glyph.alpha[if glyph.color { pixel * 4 + 3 } else { pixel }];
                    t[y as usize * cw + x as usize] = blend(bg, fg, alpha);
                }
            }
        }
        self.tile_clock = self.tile_clock.wrapping_add(1);
        let clock = self.tile_clock;
        &self.tiles.entry(key).or_insert((clock, t)).1
    }
}

/// Proportional faces for menus, tabs and the status bar, first found wins.
/// Read on the font worker; only the editor font follows editor zoom.
const UI_CANDIDATES: &[(&str, usize)] = &[
    (r"C:\Windows\Fonts\segoeui.ttf", 0),
    ("/System/Library/Fonts/SFNS.ttf", 0),
    ("/System/Library/Fonts/Helvetica.ttc", 0),
    ("/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf", 0),
    ("/usr/share/fonts/noto/NotoSans-Regular.ttf", 0),
    ("/usr/share/fonts/google-noto/NotoSans-Regular.ttf", 0),
    ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 0),
    ("/usr/share/fonts/TTF/DejaVuSans.ttf", 0),
    ("/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf", 0),
    ("/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf", 0),
];

/// Wide-coverage face for chrome text the primary face cannot draw (for
/// example Japanese file names). Loaded on a worker only after a miss.
const UI_FALLBACK_CANDIDATES: &[(&str, usize)] = &[
    (r"C:\Windows\Fonts\YuGothR.ttc", 0),
    (r"C:\Windows\Fonts\meiryo.ttc", 0),
    (r"C:\Windows\Fonts\msgothic.ttc", 0),
    (r"C:\Windows\Fonts\msyh.ttc", 0),
    (r"C:\Windows\Fonts\malgun.ttf", 0),
    ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0),
    ("/System/Library/Fonts/PingFang.ttc", 0),
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 0),
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 0),
    ("/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc", 0),
];

/// Hard bounds of the chrome glyph cache: entries and retained coverage bytes.
const UI_GLYPH_LIMIT: usize = 4096;
const UI_GLYPH_BYTES: usize = 4 << 20;
const UI_SYMBOL_CANDIDATES: &[(&str, usize)] = &[
    (r"C:\Windows\Fonts\seguiemj.ttf", 0),
    ("/System/Library/Fonts/Apple Color Emoji.ttc", 0),
    ("/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf", 0),
    ("/usr/share/fonts/noto-emoji/NotoColorEmoji.ttf", 0),
];
/// Scalars one text operation may examine. Chrome strings are clipped to a
/// few hundred pixels, so work never follows the length of a notice or name
/// (zero-advance marks included).
const UI_SCALARS: usize = 256;

/// Glyphs every chrome string relies on stay resident through eviction.
fn pinned(c: char) -> bool {
    c.is_ascii() || matches!(c, '…' | '●' | '×')
}

#[derive(Clone)]
struct UiFace {
    data: std::sync::Arc<[u8]>,
    offset: u32,
    key: swash::CacheKey,
}

/// Both optional coverage faces are read by the existing glyph-miss worker.
/// Keep symbol coverage when the primary/wide text faces have no emoji glyph.
pub(super) struct UiFallback {
    pub(super) text: Option<(Vec<u8>, usize)>,
    pub(super) symbols: Option<(Vec<u8>, usize)>,
}

/// Every face the editor font can start from, as chrome fallbacks.
fn editor_candidates() -> impl Iterator<Item = (&'static str, usize)> {
    CANDIDATES.iter().map(|(path, index, _)| (*path, *index as usize))
}

impl UiFace {
    fn read<'a>(candidates: impl IntoIterator<Item = (&'a str, usize)>) -> Option<UiFace> {
        candidates.into_iter().find_map(|(path, index)| Self::from_data(std::fs::read(path).ok()?, index))
    }
    /// Worker-only chain: proportional faces, then every face the editor font
    /// can start from, then any installed sans or monospace face. Whenever the
    /// editor font loads, chrome text therefore has a face too.
    fn symbols() -> Option<UiFace> {
        Self::read(UI_SYMBOL_CANDIDATES.iter().copied())
    }
    fn chain() -> Option<UiFace> {
        Self::chain_from(UI_CANDIDATES.iter().copied(), editor_candidates(), Self::system)
    }
    fn chain_from<'a>(
        ui: impl IntoIterator<Item = (&'a str, usize)>,
        editor: impl IntoIterator<Item = (&'a str, usize)>,
        system: impl FnOnce() -> Option<UiFace>,
    ) -> Option<UiFace> {
        Self::read(ui).or_else(|| Self::read(editor)).or_else(system)
    }
    fn system() -> Option<UiFace> {
        let db = system_fontdb();
        [fontdb::Family::SansSerif, fontdb::Family::Monospace].into_iter().find_map(|family| {
            let id = db.query(&fontdb::Query { families: &[family], ..Default::default() })?;
            db.with_face_data(id, |data, index| Self::from_data(data.to_vec(), index as usize)).flatten()
        })
    }
    fn from_data(data: Vec<u8>, index: usize) -> Option<UiFace> {
        let font = swash::FontRef::from_index(&data, index)?;
        let (offset, key) = (font.offset, font.key);
        Some(UiFace { data: data.into(), offset, key })
    }
    fn font(&self) -> swash::FontRef<'_> {
        swash::FontRef { data: &self.data, offset: self.offset, key: self.key }
    }
}

#[derive(Clone, Debug, Default)]
struct UiGlyph {
    advance: f32,
    left: i32,
    top: i32,
    width: usize,
    height: usize,
    alpha: Vec<u8>,
    color: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fallback {
    Unneeded,
    Wanted,
    Requested,
    Installed,
    Unavailable,
}

/// Chrome text face. Glyphs are coverage masks blended at draw time, so
/// theme changes never retire a cache; sizes come from the monitor scale only.
pub struct UiFont {
    id: u64,
    face: UiFace,
    fallback: Option<UiFace>,
    symbols: Option<UiFace>,
    fallback_state: Fallback,
    pub px: f32,
    pub descent: usize,
    cap: f32,
    glyphs: HashMap<char, UiGlyph>,
    glyph_lru: HashMap<char, u64>,
    glyph_clock: u64,
    scaler: swash::scale::ScaleContext,
    /// Coverage bytes retained by `glyphs`.
    bytes: usize,
    /// Type-scale faces (`tok::DISPLAY`, `TITLE`, `SMALL`) and the same-DPI
    /// monospace. All secondary faces rasterize glyphs lazily on first use so
    /// they cost nothing on the startup critical path.
    heading: Option<Box<UiFont>>,
    title: Option<Box<UiFont>>,
    small: Option<Box<UiFont>>,
    monospace: Option<Box<UiFont>>,
    #[cfg(test)]
    rasterized: usize,
}

impl UiFont {
    /// Runs on the font worker: the file is read while the window is created,
    /// then the ASCII set is rasterized once the window reports its scale.
    pub fn startup(px: std::sync::mpsc::Receiver<f32>) -> Option<UiFont> {
        let face = UiFace::chain()?;
        let mono = default_editor_prepared().map(|p| p.face);
        #[cfg(feature = "frame-harness")]
        crate::trace::mark("chrome fonts parsed");
        let px = px.recv().ok()?;
        #[cfg(all(target_os = "macos", feature = "frame-harness"))]
        crate::trace::mark("chrome font scale received");
        let mut font = Self::from_face(face, px)?;
        font.monospace = mono.and_then(|face| Self::lazy(face, px)).map(Box::new);
        #[cfg(feature = "frame-harness")]
        crate::trace::mark("chrome fonts rasterized");
        Some(font)
    }
    /// Worker-only (reads files).
    pub fn load(px: f32) -> Option<UiFont> {
        let mut font = Self::from_face(UiFace::chain()?, px)?;
        font.monospace = default_editor_prepared().and_then(|p| Self::lazy(p.face, px)).map(Box::new);
        font.install_symbols(UiFace::symbols());
        Some(font)
    }
    fn from_face(face: UiFace, px: f32) -> Option<UiFont> {
        use crate::chrome::tok;
        let mut font = Self::single_face(face.clone(), px)?;
        let scaled = |size: f64| px * (size / tok::BODY) as f32;
        font.title = Self::lazy(face.clone(), scaled(tok::TITLE)).map(Box::new);
        font.small = Self::lazy(face.clone(), scaled(tok::SMALL)).map(Box::new);
        font.heading = Self::lazy(face, scaled(tok::DISPLAY)).map(Box::new);
        Some(font)
    }
    /// A face whose glyphs are rasterized only when first drawn.
    fn lazy(face: UiFace, px: f32) -> Option<UiFont> {
        let px = if px.is_finite() { px.clamp(4.0, 160.0) } else { 14.0 };
        Self::bare(face, px)
    }
    fn single_face(face: UiFace, px: f32) -> Option<UiFont> {
        let px = if px.is_finite() { px.clamp(4.0, 160.0) } else { 14.0 };
        Self::at_pixels(face, px)
    }
    // Editor zoom already supplies bounded physical pixels (up to 256),
    // independently of chrome's smaller size limit.
    fn at_pixels(face: UiFace, px: f32) -> Option<UiFont> {
        let mut font = Self::bare(face, px)?;
        font.prepare((' '..='~').chain(['…', '●', '×']));
        Some(font)
    }
    fn bare(face: UiFace, px: f32) -> Option<UiFont> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let metrics = face.font().metrics(&[]).scale(px);
        let font = UiFont {
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            face,
            fallback: None,
            symbols: None,
            fallback_state: Fallback::Unneeded,
            px,
            descent: metrics.descent.abs().ceil() as usize,
            cap: if metrics.cap_height > 0.0 { metrics.cap_height } else { metrics.ascent * 0.7 },
            glyphs: HashMap::new(),
            glyph_lru: HashMap::new(),
            glyph_clock: 0,
            scaler: swash::scale::ScaleContext::new(),
            bytes: 0,
            heading: None,
            title: None,
            small: None,
            monospace: None,
            #[cfg(test)]
            rasterized: 0,
        };
        Some(font)
    }

    /// Reuses immutable font bytes; no disk access or system-font scan.
    pub(super) fn variant(&self, px: f32) -> Option<Self> {
        let mut font = Self::from_face(self.face.clone(), px)?;
        font.monospace = self.monospace.as_ref().and_then(|mono| Self::lazy(mono.face.clone(), px)).map(Box::new);
        font.install_symbols(self.symbols.clone());
        font.fallback = self.fallback.clone();
        font.fallback_state = self.fallback_state;
        for face in font.faces_mut() {
            face.fallback = self.fallback.clone();
            face.fallback_state = self.fallback_state;
        }
        Some(font)
    }

    /// The nested type-scale and monospace faces (never `self`).
    fn faces(&self) -> impl Iterator<Item = &UiFont> {
        [&self.heading, &self.title, &self.small, &self.monospace].into_iter().flatten().map(|face| &**face)
    }
    fn faces_mut(&mut self) -> impl Iterator<Item = &mut UiFont> {
        [&mut self.heading, &mut self.title, &mut self.small, &mut self.monospace]
            .into_iter()
            .flatten()
            .map(|face| &mut **face)
    }

    fn install_symbols(&mut self, face: Option<UiFace>) {
        self.symbols = face.clone();
        for font in self.faces_mut() {
            font.symbols = face.clone();
        }
    }
    /// Same-DPI monospace loaded with the chrome face on its font worker.
    pub(super) fn monospace(&mut self) -> &mut Self {
        if self.monospace.is_some() { self.monospace.as_deref_mut().unwrap() } else { self }
    }
    /// `tok::DISPLAY`: the about name and welcome headings.
    pub(super) fn heading(&mut self) -> &mut Self {
        if self.heading.is_some() { self.heading.as_deref_mut().unwrap() } else { self }
    }
    /// `tok::TITLE`: card and page titles.
    pub(super) fn title(&mut self) -> &mut Self {
        if self.title.is_some() { self.title.as_deref_mut().unwrap() } else { self }
    }
    /// `tok::SMALL`: secondary hints, counts and key hints.
    pub(super) fn small(&mut self) -> &mut Self {
        if self.small.is_some() { self.small.as_deref_mut().unwrap() } else { self }
    }

    /// Identity of this face; fallback results are bound only to the face
    /// that asked for them.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The existing worker reads optional text/symbol coverage after a glyph miss.
    pub(super) fn needs_symbols(&self) -> bool {
        self.symbols.is_none()
    }
    pub(super) fn read_fallback(include_symbols: bool) -> UiFallback {
        fn read(candidates: &[(&str, usize)]) -> Option<(Vec<u8>, usize)> {
            candidates.iter().find_map(|(path, index)| {
                let data = std::fs::read(path).ok()?;
                swash::FontRef::from_index(&data, *index)?;
                Some((data, *index))
            })
        }
        UiFallback {
            text: read(UI_FALLBACK_CANDIDATES),
            symbols: if include_symbols { read(UI_SYMBOL_CANDIDATES) } else { None },
        }
    }
    /// True once per font when a glyph was missing and no fallback was tried.
    pub fn take_fallback_request(&mut self) -> bool {
        let wanted =
            self.fallback_state == Fallback::Wanted || self.faces().any(|font| font.fallback_state == Fallback::Wanted);
        if wanted {
            self.fallback_state = Fallback::Requested;
        }
        wanted
    }
    pub(super) fn install_fallback(&mut self, faces: UiFallback) {
        if let Some(face) = faces.symbols.and_then(|(data, index)| UiFace::from_data(data, index)) {
            self.install_symbols(Some(face));
        }
        self.install_shared_fallback(faces.text.and_then(|(data, index)| UiFace::from_data(data, index)));
    }
    fn install_shared_fallback(&mut self, face: Option<UiFace>) {
        for font in self.faces_mut() {
            font.install_shared_fallback(face.clone());
        }
        self.fallback = face;
        self.fallback_state = if self.fallback.is_some() { Fallback::Installed } else { Fallback::Unavailable };
        // Glyphs drawn as missing boxes are rasterized again from the new face.
        let charmap = self.face.font().charmap();
        self.glyphs.retain(|c, _| c.is_ascii() || charmap.map(*c) != 0);
        self.glyph_lru.retain(|c, _| self.glyphs.contains_key(c));
        self.bytes = self.glyphs.values().map(|g| g.alpha.len()).sum();
    }
    pub(super) fn copy_fallback_from(&mut self, other: &Self) {
        if other.symbols.is_some() {
            self.install_symbols(other.symbols.clone());
        }
        self.install_shared_fallback(other.fallback.clone());
    }
    pub(super) fn fallback_finished(&self) -> bool {
        matches!(self.fallback_state, Fallback::Installed | Fallback::Unavailable)
    }

    fn prepare(&mut self, chars: impl Iterator<Item = char>) {
        let resident = self.glyphs.len();
        let missing = admit_lru(&mut self.glyphs, &mut self.glyph_lru, chars, UI_GLYPH_LIMIT, pinned);
        if self.glyphs.len() != resident {
            // Admission evicted entries; account their bytes once.
            self.bytes = self.glyphs.values().map(|g| g.alpha.len()).sum();
        }
        if missing.is_empty() {
            return;
        }
        let primary = self.face.font();
        for c in missing {
            let mut font = primary;
            let mut id = primary.charmap().map(c);
            if id == 0 && !c.is_control() {
                match (&self.fallback, self.fallback_state) {
                    (Some(fallback), _) if fallback.font().charmap().map(c) != 0 => {
                        font = fallback.font();
                        id = font.charmap().map(c);
                    }
                    (None, Fallback::Unneeded) => self.fallback_state = Fallback::Wanted,
                    _ => {}
                }
            }
            if id == 0
                && let Some(symbols) = &self.symbols
            {
                let candidate = symbols.font();
                if candidate.charmap().map(c) != 0 {
                    font = candidate;
                    id = candidate.charmap().map(c);
                }
            }
            let advance = font.glyph_metrics(&[]).scale(self.px).advance_width(id);
            let mut scaler = self.scaler.builder(font).size(self.px).hint(true).build();
            let image = swash::scale::Render::new(&[
                swash::scale::Source::ColorOutline(0),
                swash::scale::Source::ColorBitmap(swash::scale::StrikeWith::BestFit),
                swash::scale::Source::Outline,
            ])
            .render(&mut scaler, id);
            #[cfg(test)]
            {
                self.rasterized += 1;
            }
            let mut glyph = image.map_or_else(
                || UiGlyph { advance, ..Default::default() },
                |image| {
                    use swash::scale::image::Content;
                    let (width, height) = (image.placement.width as usize, image.placement.height as usize);
                    let color = image.content == Content::Color;
                    let alpha = match image.content {
                        Content::Mask => image.data,
                        Content::SubpixelMask => image.data.as_chunks::<4>().0.iter().map(|p| p[0]).collect(),
                        Content::Color => image.data,
                    };
                    UiGlyph {
                        advance,
                        left: image.placement.left,
                        top: image.placement.top,
                        width,
                        height,
                        alpha,
                        color,
                    }
                },
            );
            if glyph.alpha.len() != glyph.width * glyph.height * if glyph.color { 4 } else { 1 } {
                glyph = UiGlyph { advance, ..Default::default() };
            }
            if self.bytes + glyph.alpha.len() > UI_GLYPH_BYTES && !pinned(c) {
                let target = (UI_GLYPH_BYTES * 3 / 4).min(UI_GLYPH_BYTES.saturating_sub(glyph.alpha.len()));
                evict_ui_glyphs_to_bytes(&mut self.glyphs, &mut self.glyph_lru, &mut self.bytes, target);
                if self.bytes + glyph.alpha.len() > UI_GLYPH_BYTES {
                    // Refused: keep the advance so layout stays stable, draw nothing.
                    glyph = UiGlyph { advance, ..Default::default() };
                }
            }
            if let Some(old) = self.glyphs.insert(c, glyph) {
                self.bytes = self.bytes.saturating_sub(old.alpha.len());
            }
            self.bytes += self.glyphs[&c].alpha.len();
            if !pinned(c) {
                self.glyph_clock = self.glyph_clock.wrapping_add(1);
                self.glyph_lru.insert(c, self.glyph_clock);
            }
        }
    }

    fn advance(&mut self, c: char) -> f32 {
        if !self.glyphs.contains_key(&c) {
            self.prepare(std::iter::once(c));
        } else if !pinned(c)
            && let Some(stamp) = self.glyph_lru.get_mut(&c)
        {
            self.glyph_clock = self.glyph_clock.wrapping_add(1);
            *stamp = self.glyph_clock;
        }
        self.glyphs.get(&c).map_or(0.0, |glyph| glyph.advance)
    }

    /// Width of `text`, at most `cap`. Stops at the cap or after `UI_SCALARS`
    /// scalars, so only what could be visible is ever rasterized.
    pub fn measure(&mut self, text: &str, cap: usize) -> usize {
        let mut used = 0.0;
        for c in text.chars().take(UI_SCALARS) {
            used += self.advance(c);
            if used.ceil() as usize >= cap {
                return cap;
            }
        }
        (used.ceil() as usize).min(cap)
    }

    /// Advance of a short chrome string (labels, fields) in physical pixels.
    pub fn width(&mut self, text: &str) -> usize {
        self.measure(text, usize::MAX)
    }

    /// Fits `text` into `max` pixels as a prefix of `text`, followed by an
    /// ellipsis when it was cut. Never examines more than `UI_SCALARS` scalars.
    pub fn fit(&mut self, text: &str, max: usize) -> String {
        let ellipsis = self.advance('…');
        let (mut used, mut out, mut widths) = (0.0f32, String::new(), Vec::new());
        let mut cut = false;
        for (index, c) in text.chars().enumerate() {
            let advance = if index < UI_SCALARS { self.advance(c) } else { f32::INFINITY };
            if (used + advance).ceil() as usize > max {
                cut = true;
                break;
            }
            used += advance;
            out.push(c);
            widths.push(advance);
        }
        if !cut {
            return out;
        }
        while ((used + ellipsis).ceil() as usize > max || widths.len() >= UI_SCALARS)
            && let Some(advance) = widths.pop()
        {
            used -= advance;
            out.pop();
        }
        if (used + ellipsis).ceil() as usize <= max {
            out.push('…');
        }
        out
    }

    /// Fit a bounded suffix with a leading ellipsis when a prefix is omitted.
    /// Reverse iteration keeps work bounded even for very long field values.
    pub fn fit_tail(&mut self, text: &str, max: usize) -> String {
        use unicode_segmentation::UnicodeSegmentation;
        let ellipsis = self.advance('…');
        let start = text.char_indices().rev().nth(UI_SCALARS - 1).map_or(0, |(byte, _)| byte);
        let tail = &text[start..];
        let mut used = 0.0f32;
        let mut suffix = Vec::new();
        let mut cut = start != 0;
        let mut scalars = 0;
        for (byte, cluster) in tail.grapheme_indices(true).rev() {
            // The bounded slice may begin inside a cluster from the original
            // input. Omit that first cluster rather than expose a broken mark.
            if start != 0 && byte == 0 {
                break;
            }
            let display = kwil_view_model::palette_session::display_text(cluster);
            scalars += display.chars().count();
            if scalars >= UI_SCALARS {
                cut = true;
                break;
            }
            let advance: f32 = display.chars().map(|c| self.advance(c)).sum();
            if (used + advance).ceil() as usize > max {
                cut = true;
                break;
            }
            used += advance;
            suffix.push((display, advance));
        }
        if cut {
            while (used + ellipsis).ceil() as usize > max
                && let Some((_, advance)) = suffix.pop()
            {
                used -= advance;
            }
        }
        let mut out = String::new();
        if cut && (used + ellipsis).ceil() as usize <= max {
            out.push('…');
        }
        for (display, _) in suffix.into_iter().rev() {
            out.push_str(&display);
        }
        out
    }

    /// Baseline that centres capital letters in a box of `height` at `top`.
    pub fn baseline(&self, top: usize, height: usize) -> usize {
        top + ((height as f32 + self.cap) / 2.0).round() as usize
    }

    /// Blends `text` onto `buf` from pen position `x` on `baseline`, clipped to
    /// `clip`. Glyphs are prepared one at a time and only until the pen leaves
    /// the clip. Returns the pen position after the drawn text.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        buf: &mut [u32],
        stride: usize,
        clip: crate::Rect,
        x: usize,
        baseline: usize,
        text: &str,
        color: u32,
    ) -> usize {
        self.draw_styled(buf, stride, clip, x, baseline, text, color, false)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn draw_styled(
        &mut self,
        buf: &mut [u32],
        stride: usize,
        clip: crate::Rect,
        x: usize,
        baseline: usize,
        text: &str,
        color: u32,
        italic: bool,
    ) -> usize {
        let (right, bottom) = (clip.x + clip.w, (clip.y + clip.h).min(buf.len() / stride.max(1)));
        let mut pen = x as f32;
        for c in text.chars().take(UI_SCALARS) {
            if pen >= right as f32 {
                break;
            }
            let advance = self.advance(c);
            if let Some(glyph) = self.glyphs.get(&c) {
                let left = pen.round() as i32 + glyph.left;
                let top = baseline as i32 - glyph.top;
                for gy in 0..glyph.height {
                    let y = top + gy as i32;
                    if y < clip.y as i32 || y >= bottom as i32 {
                        continue;
                    }
                    let row = y as usize * stride;
                    for gx in 0..glyph.width {
                        let shear = if italic { (glyph.height.saturating_sub(gy) / 5) as i32 } else { 0 };
                        let px = left + gx as i32 + shear;
                        let index = (gy * glyph.width + gx) * if glyph.color { 4 } else { 1 };
                        let a = glyph.alpha[index + if glyph.color { 3 } else { 0 }];
                        if a == 0 || px < clip.x as i32 || px >= right.min(stride) as i32 {
                            continue;
                        }
                        let dst = &mut buf[row + px as usize];
                        *dst = if glyph.color {
                            let rgba = &glyph.alpha[index..index + 4];
                            let inverse = 255 - u32::from(a);
                            let channel = |shift: u32, value: u8| {
                                (u32::from(value) + (((*dst >> shift) & 255) * inverse + 127) / 255).min(255)
                            };
                            (channel(16, rgba[0]) << 16) | (channel(8, rgba[1]) << 8) | channel(0, rgba[2])
                        } else {
                            blend(*dst, color, a)
                        };
                    }
                }
            }
            pen += advance;
        }
        pen.ceil() as usize
    }

    /// Pen offset of the `index`-th character, for mnemonic underlines.
    pub fn offset_of(&mut self, text: &str, index: usize) -> (usize, usize) {
        let before: String = text.chars().take(index).collect();
        let at: String = text.chars().skip(index).take(1).collect();
        (self.width(&before), self.width(&at))
    }
}

/// Characters `required` still needs rasterized, never more than the cache can
/// hold. When admitting would overflow it, the least-recently-used unpinned
/// entries are evicted first (preserving pinned and hot glyphs); whatever still
/// does not fit is refused, never over-admitted.
fn admit_lru<V>(
    cache: &mut HashMap<char, V>,
    lru: &mut HashMap<char, u64>,
    required: impl Iterator<Item = char>,
    limit: usize,
    pinned: impl Fn(char) -> bool,
) -> Vec<char> {
    let mut required: Vec<char> = required.collect();
    required.sort_unstable();
    required.dedup();
    let missing = |cache: &HashMap<char, V>| -> Vec<char> {
        required.iter().copied().filter(|c| !cache.contains_key(c)).collect()
    };
    let first = missing(cache);
    if first.is_empty() || cache.len() + first.len() <= limit {
        return first;
    }
    let needed = (cache.len() + first.len()).saturating_sub(limit);
    let target_evict = needed.max(limit / 4);
    let mut order: Vec<(u64, char)> =
        lru.iter().filter(|(c, _)| !pinned(**c) && cache.contains_key(c)).map(|(&c, &s)| (s, c)).collect();
    let remove = target_evict.min(order.len());
    if remove > 0 {
        if remove < order.len() {
            order.select_nth_unstable_by_key(remove - 1, |&(stamp, _)| stamp);
        }
        for (_, c) in order.into_iter().take(remove) {
            cache.remove(&c);
            lru.remove(&c);
        }
    }
    if cache.len() + missing(cache).len() > limit {
        let still_needed = (cache.len() + missing(cache).len()).saturating_sub(limit);
        let fallback: Vec<char> = cache.keys().copied().filter(|c| !pinned(*c)).take(still_needed).collect();
        for c in fallback {
            cache.remove(&c);
            lru.remove(&c);
        }
    }
    let mut missing = missing(cache);
    missing.truncate(limit.saturating_sub(cache.len()));
    missing
}

fn evict_ui_glyphs_to_bytes(
    glyphs: &mut HashMap<char, UiGlyph>,
    lru: &mut HashMap<char, u64>,
    bytes: &mut usize,
    target_bytes: usize,
) {
    if *bytes <= target_bytes {
        return;
    }
    let mut order: Vec<(u64, char)> =
        lru.iter().filter(|(c, _)| !pinned(**c) && glyphs.contains_key(c)).map(|(&c, &s)| (s, c)).collect();
    order.sort_unstable_by_key(|&(stamp, _)| stamp);
    for (_, c) in order {
        if *bytes <= target_bytes {
            break;
        }
        if let Some(removed) = glyphs.remove(&c) {
            *bytes = bytes.saturating_sub(removed.alpha.len());
        }
        lru.remove(&c);
    }
    if *bytes > target_bytes {
        let fallback: Vec<char> = glyphs.keys().copied().filter(|c| !pinned(*c)).collect();
        for c in fallback {
            if *bytes <= target_bytes {
                break;
            }
            if let Some(removed) = glyphs.remove(&c) {
                *bytes = bytes.saturating_sub(removed.alpha.len());
            }
            lru.remove(&c);
        }
    }
}

/// One worker job at a time, coalescing requests made meanwhile into a single
/// follow-up (the editor font reload uses the same rule).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Coalesce {
    running: bool,
    again: bool,
}

impl Coalesce {
    /// Returns true when the caller must start a job now.
    pub(crate) fn request(&mut self) -> bool {
        if self.running {
            self.again = true;
            return false;
        }
        self.running = true;
        true
    }
    /// The running job finished. Returns true when a newer request is waiting;
    /// the caller then starts exactly one replacement job.
    pub(crate) fn finished(&mut self) -> bool {
        self.running = std::mem::take(&mut self.again);
        self.running
    }
}

/// The wide-coverage face read: at most one worker per App. Each job is
/// fenced to the `UiFont::id` that asked; a result for an older face is never
/// installed into a newer one, which gets one coalesced retry instead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FallbackJobs {
    running: Option<u64>,
    wanted: Option<u64>,
}

impl FallbackJobs {
    /// Face `id` missed a glyph. Returns the id to start a job for now, if any.
    pub(crate) fn request(&mut self, id: u64) -> Option<u64> {
        if self.running.is_some() {
            self.wanted = Some(id);
            return None;
        }
        self.running = Some(id);
        Some(id)
    }
    /// The job for `id` finished while `current` is the installed face.
    /// Returns whether to bind the result, and a job to start for `current`.
    pub(crate) fn finished(&mut self, id: u64, current: Option<u64>) -> (bool, Option<u64>) {
        self.running = None;
        let bind = current == Some(id);
        let next = self.wanted.take().filter(|wanted| !bind && current == Some(*wanted));
        self.running = next;
        (bind, next)
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        self.canceled.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}
fn move_rows(rows: &mut Vec<usize>, delta: i64, ch: usize, visible: usize) {
    let shift = delta * ch as i64;
    rows.retain_mut(|y| {
        // The status field is fixed while text pixels scroll.
        if *y >= visible * ch {
            return true;
        }
        let next = *y as i64 - shift;
        if (0..(visible * ch) as i64).contains(&next) {
            *y = next as usize;
            true
        } else {
            false
        }
    });
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_ascii_tiles_match_the_hinted_chrome_rasterizer() {
        let (data, index, family) = CANDIDATES
            .iter()
            .find_map(|(path, index, family)| Some((std::fs::read(path).ok()?, *index, *family)))
            .expect("a system monospace face");
        let previous = fontdue::Font::from_bytes(
            data.clone(),
            fontdue::FontSettings { collection_index: index, ..Default::default() },
        )
        .unwrap();
        for px in [14.0, 17.5, 21.0, 28.0, 192.0, 256.0] {
            let reference = UiFont::at_pixels(UiFace::from_data(data.clone(), index as usize).unwrap(), px).unwrap();
            let mut editor = Font::from_bytes(data.clone(), index, px, family).unwrap();
            let lines = previous.horizontal_line_metrics(px).unwrap();
            assert_eq!(editor.cw, previous.metrics('M', px).advance_width.round().max(1.0) as usize);
            assert_eq!(editor.ch, (lines.ascent - lines.descent + lines.line_gap).ceil() as usize + 2);
            assert_eq!(editor.baseline, lines.ascent.ceil() as i32 + 1);
            for c in b' '..=b'~' {
                let glyph = &reference.glyphs[&(c as char)];
                let mut expected = vec![0x182230; editor.cw * editor.ch];
                for gy in 0..glyph.height {
                    for gx in 0..glyph.width {
                        let x = glyph.left + gx as i32;
                        let y = editor.baseline - glyph.top + gy as i32;
                        if x >= 0 && y >= 0 && (x as usize) < editor.cw && (y as usize) < editor.ch {
                            expected[y as usize * editor.cw + x as usize] =
                                blend(0x182230, 0xddeeff, glyph.alpha[gy * glyph.width + gx]);
                        }
                    }
                }
                assert_eq!(editor.tile(c, 0xddeeff, 0x182230), expected, "ASCII {c} at {px} px");
            }
        }
    }

    #[test]
    #[cfg(windows)]
    fn startup_defers_symbol_file_and_fallback_keeps_the_same_emoji_pixels() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        tx.send(14.0).unwrap();
        let mut startup = UiFont::startup(rx).unwrap();
        assert!(startup.symbols.is_none(), "startup must not read the optional emoji font");
        let faces = UiFont::read_fallback(startup.needs_symbols());
        assert!(faces.symbols.is_some(), "Windows ships the symbol face used by this regression");
        startup.install_fallback(faces);
        let mut reference = UiFont::load(14.0).unwrap();
        reference.install_fallback(UiFont::read_fallback(reference.needs_symbols()));
        for font in [&mut startup, &mut reference] {
            font.prepare(['🚀'].into_iter());
        }
        let a = &startup.glyphs[&'🚀'];
        let b = &reference.glyphs[&'🚀'];
        assert_eq!(
            (a.advance, a.width, a.height, a.color, &a.alpha),
            (b.advance, b.width, b.height, b.color, &b.alpha)
        );
        assert!(!a.alpha.is_empty(), "the deferred face must render the actual glyph");
        assert!(!startup.needs_symbols());
        startup.install_fallback(UiFallback { text: None, symbols: None });
        assert!(!startup.needs_symbols(), "a later missing optional face must not evict installed coverage");
    }

    #[test]
    #[cfg(windows)]
    fn startup_font_uses_requested_monitor_pixels_before_first_frame() {
        for scale in [1.25, 1.5, 2.0] {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let worker = std::thread::spawn(move || Font::startup(rx));
            let expected = crate::zoom::Zoom::default().physical_px(14.0, scale);
            crate::zoom::start_font_rasterization(tx, 14.0, scale, crate::zoom::Zoom::default()).unwrap();
            let font = worker.join().unwrap().expect("Windows default monospace font");
            assert_eq!(font.px, expected, "first-frame rasterization must use the actual monitor DPI");
            let reference = Font::load(expected).unwrap();
            assert_eq!((font.cw, font.ch), (reference.cw, reference.ch));
            assert!(font.cw > Font::load(14.0).unwrap().cw);
        }
    }
    #[test]
    fn ui_glyph_eviction_prefers_oldest_unpinned_and_keeps_hot_entries() {
        let mut cache: HashMap<char, ()> = HashMap::new();
        let mut lru: HashMap<char, u64> = HashMap::new();
        cache.insert('a', ());
        cache.insert('é', ());
        lru.insert('é', 100); // most recently used
        for (i, c) in (0x4e00u32..0x4e00 + 6).filter_map(char::from_u32).enumerate() {
            cache.insert(c, ());
            lru.insert(c, i as u64 + 1); // older entries
        }
        let text = "aé界\u{3042}\u{3044}";
        let missing = admit_lru(&mut cache, &mut lru, text.chars(), 10, |c: char| c.is_ascii());
        assert!(cache.contains_key(&'é'), "recently-used unpinned glyph survives partial LRU eviction");
        assert!(!cache.contains_key(&'\u{4e00}'), "oldest unpinned glyph is evicted first");
        assert!(missing.contains(&'界') && missing.contains(&'\u{3042}'));
        assert!(!missing.contains(&'a'), "ASCII survives eviction");
        assert!(cache.len() + missing.len() <= 10);
        // Without overflow nothing is evicted and only new glyphs are missing.
        let mut cache: HashMap<char, ()> = [('a', ()), ('é', ())].into();
        let mut lru: HashMap<char, u64> = [('é', 1)].into();
        assert_eq!(admit_lru(&mut cache, &mut lru, "aé界".chars(), 10, |c: char| c.is_ascii()), vec!['界']);
        assert!(cache.contains_key(&'é'));
    }

    #[test]
    fn dpi_font_reloads_run_one_job_and_coalesce_the_rest() {
        let mut jobs = Coalesce::default();
        assert!(jobs.request(), "first change starts a job");
        let started = (0..20).filter(|_| jobs.request()).count();
        assert_eq!(started, 0, "changes during a job never start another thread");
        assert!(jobs.finished(), "exactly one follow-up for the latest scale");
        assert!(!jobs.request(), "the follow-up is still running");
        assert!(jobs.finished(), "the request during the follow-up is honoured once");
        assert!(!jobs.finished(), "then the guard is idle");
        assert!(jobs.request());
    }

    #[test]
    fn ui_face_chain_covers_every_editor_start_face() {
        // A missing proportional face must never leave menus blank while the
        // editor font itself loaded from one of its candidates. This drives the
        // production chain with only its proportional list made unavailable.
        let unavailable = [("Z:/no/such/ui-face.ttf", 0usize)];
        let face = UiFace::chain_from(unavailable, editor_candidates(), || None);
        if CANDIDATES.iter().any(|(path, ..)| std::path::Path::new(path).exists()) {
            let face = face.expect("an existing editor face is a usable chrome face");
            let font = UiFont::from_face(face, 14.0).unwrap();
            assert!(font.glyphs.get(&'M').is_some_and(|g| g.advance > 0.0), "labels have visible glyphs");
            assert!(UiFace::chain().is_some(), "the production chain finds a face on this machine");
        }
        // The system scan is the last link, reached only when both lists fail.
        let mut scanned = false;
        assert!(
            UiFace::chain_from(unavailable, unavailable, || {
                scanned = true;
                None
            })
            .is_none()
        );
        assert!(scanned);
    }

    #[test]
    fn glyph_admission_never_exceeds_the_cache_bound() {
        let mut cache: HashMap<char, ()> = ('a'..='z').map(|c| (c, ())).collect();
        let mut lru: HashMap<char, u64> = HashMap::new();
        for (i, c) in ('\u{4e00}'..'\u{4e40}').enumerate() {
            cache.insert(c, ());
            lru.insert(c, i as u64 + 1);
        }
        let required = ('\u{5000}'..'\u{6000}').chain("abc".chars());
        let missing = admit_lru(&mut cache, &mut lru, required, 100, |c: char| c.is_ascii());
        assert!(cache.len() + missing.len() <= 100, "{} + {}", cache.len(), missing.len());
        assert!(cache.contains_key(&'a'), "pinned glyphs stay resident");
    }

    #[test]
    #[cfg(windows)]
    fn huge_distinct_notice_rasterizes_only_a_visible_prefix_with_a_stable_ellipsis() {
        let mut font = UiFont::load(14.0).expect("Windows chrome face");
        let resident = font.glyphs.len();
        // 6000 distinct scalars: far more than the cache could ever hold.
        let text: String = (0x4e00u32..0x4e00 + 6000).filter_map(char::from_u32).collect();
        font.rasterized = 0;
        let fitted = font.fit(&text, 300);
        assert!(fitted.ends_with('…'));
        let prefix = fitted.trim_end_matches('…');
        assert!(text.starts_with(prefix) && !prefix.is_empty(), "a true prefix of the notice");
        assert!(font.rasterized <= UI_SCALARS, "rasterized {}", font.rasterized);
        assert!(font.measure(&fitted, usize::MAX) <= 300);
        assert!(font.glyphs.len() <= UI_GLYPH_LIMIT && font.bytes <= UI_GLYPH_BYTES);
        assert_eq!(font.fit(&text, 300), fitted, "the same input fits to the same prefix");
        // Zero-advance marks cannot make work follow the input length.
        let marks: String = std::iter::once('a').chain(std::iter::repeat_n('\u{301}', 50_000)).collect();
        font.rasterized = 0;
        let fitted = font.fit(&marks, 300);
        assert!(fitted.chars().count() <= UI_SCALARS && fitted.starts_with('a') && fitted.ends_with('…'));
        assert!(font.rasterized <= 2, "one combining glyph, not 50 000 lookups");
        let mut pixels = vec![0u32; 400 * 40];
        // Drawing the fitted combining-mark string must actually reach the
        // marker, not truncate scalar 257 after fit has promised an ellipsis.
        let clip = crate::Rect { x: 0, y: 0, w: 400, h: 40 };
        let end = font.draw(&mut pixels, 400, clip, 0, 30, &fitted, 0xffffff);
        let prefix = fitted.strip_suffix('…').unwrap();
        let mut prefix_pixels = vec![0u32; 400 * 40];
        let prefix_end = font.draw(&mut prefix_pixels, 400, clip, 0, 30, prefix, 0xffffff);
        assert!(end > prefix_end && pixels != prefix_pixels, "rendered ellipsis must survive the scalar limit");
        font.rasterized = 0;
        font.draw(&mut pixels, 400, crate::Rect { x: 0, y: 0, w: 120, h: 40 }, 0, 30, &text, 0xffffff);
        assert!(font.rasterized <= UI_SCALARS, "drawing stops at the clip");
        assert!(font.glyphs.len() >= resident, "pinned glyphs were never evicted");
        assert!(font.glyphs.contains_key(&'…') && font.glyphs.contains_key(&'M'));
    }

    #[test]
    fn fallback_reads_stay_single_and_never_bind_a_newer_face() {
        let mut jobs = FallbackJobs::default();
        assert_eq!(jobs.request(1), Some(1), "face 1 starts the only read");
        // Two DPI reloads complete and both new faces miss glyphs meanwhile.
        assert_eq!(jobs.request(2), None);
        assert_eq!(jobs.request(3), None);
        // The read for face 1 lands while face 3 is installed.
        assert_eq!(jobs.finished(1, Some(3)), (false, Some(3)), "stale result is dropped; one retry for face 3");
        assert_eq!(jobs.request(3), None, "still one read at a time");
        assert_eq!(jobs.finished(3, Some(3)), (true, None), "the current face binds its own result");
        // A result for a face that is no longer installed starts nothing new.
        assert_eq!(jobs.request(4), Some(4));
        assert_eq!(jobs.finished(4, Some(5)), (false, None));
        assert_eq!(jobs.request(5), Some(5), "the guard is free again");
    }

    #[test]
    fn deferred_glyph_damage_follows_scroll_copy() {
        let mut rows = vec![0, 40, 100, 180];
        move_rows(&mut rows, 2, 20, 10);
        assert_eq!(rows, vec![0, 60, 140]);
        move_rows(&mut rows, -3, 20, 10);
        assert_eq!(rows, vec![60, 120]);
    }
    fn waiting_font(ys: Vec<usize>) -> (Font, TileKey) {
        let key = TileKey { text: "界".into(), columns: 2, fg: 1, bg: 0 };
        let font = Font {
            cw: 1,
            ch: 10,
            ligatures: true,
            ligature_mask: u16::MAX,
            ligature_probe: None,
            family: "monospace".into(),
            glyphs: vec![],
            baseline: 8,
            tiles: HashMap::new(),
            tile_clock: 0,
            px: 8.0,
            generation: 1,
            unicode: HashMap::new(),
            unicode_clock: 0,
            waiting: HashMap::from([(key.clone(), ys)]),
            sender: None,
            unicode_bytes: 0,
            tab_size: 4,
            retry_rows: Default::default(),
            canceled: Default::default(),
        };
        (font, key)
    }
    #[test]
    fn kw46_runtime_font_line_height_changes_cell_and_baseline() {
        let (mut font, _) = waiting_font(vec![]);
        let settings = kwil_core_commands::settings::FontSettings { line_height: 3.0, ..Default::default() };
        font.apply_preferences(&settings);
        assert_eq!(font.ch, 24);
        assert_eq!(font.baseline, 15);
    }
    #[test]
    fn kw46_runtime_font_ligatures_select_the_shape_path() {
        let (mut font, _) = waiting_font(vec![]);
        font.apply_preferences(&kwil_core_commands::settings::FontSettings { ligatures: false, ..Default::default() });
        assert!(!font.shapes_ligatures(b"a != b => c"));
        font.apply_preferences(&Default::default());
        assert!(font.shapes_ligatures(b"a != b => c"));
        assert!(!font.shapes_ligatures(b"ordinary ASCII"));
    }
    #[test]
    fn glyph_arrival_between_queued_scroll_and_paint_damages_moved_row() {
        let (mut font, key) = waiting_font(vec![50]);
        let mut pending = crate::Damage::default();
        crate::queue_damage(
            &mut pending,
            crate::Damage { scroll: 2, rows: vec![8, 9], ..Default::default() },
            10,
            Some(&mut font),
        );
        let arrived = crate::glyph_damage(&mut font, Tile { key, pixels: vec![0; 20] }, 10);
        assert_eq!(arrived.rows, vec![3]);
        crate::queue_damage(&mut pending, arrived, 10, Some(&mut font));
        crate::queue_damage(
            &mut pending,
            crate::Damage { scroll: 1, rows: vec![9], ..Default::default() },
            10,
            Some(&mut font),
        );
        assert!(pending.rows.contains(&2));
        assert!(!pending.rows.contains(&5));
        assert_eq!(pending.scroll, 3);
    }
    #[test]
    fn ligature_mask_gates_shaping_per_pair_and_consolas_stays_on_fast_path() {
        let (mut font, _) = waiting_font(vec![]);
        font.ligature_mask = 0;
        assert!(!font.shapes_ligatures(b"a != b => c :: d"));
        font.ligature_mask = 1u16.wrapping_shl(0); // only "->"
        assert!(font.shapes_ligatures(b"fn f() -> i32"));
        assert!(!font.shapes_ligatures(b"a != b => c :: d"));
        if let Some(loaded) = Font::load(14.0)
            && loaded.family == "Consolas"
        {
            assert_eq!(loaded.ligature_mask, 0);
            assert!(!loaded.shapes_ligatures(b"a != b => c :: d -> e && f || g"));
        }
    }
    #[test]
    fn queued_scroll_preserves_fixed_status_glyph_damage() {
        let (mut font, key) = waiting_font(vec![100]);
        let mut pending = crate::Damage::default();
        crate::queue_damage(&mut pending, crate::Damage { scroll: 2, ..Default::default() }, 10, Some(&mut font));
        let arrived = crate::glyph_damage(&mut font, Tile { key, pixels: vec![0; 20] }, 10);
        assert!(arrived.status);
        assert!(arrived.rows.is_empty());
    }

    #[test]
    fn startup_font_defers_ligature_probe_and_lazy_ui_faces() {
        let (ui_tx, ui_rx) = std::sync::mpsc::sync_channel(1);
        ui_tx.send(14.0).unwrap();
        let ui_font = UiFont::startup(ui_rx).expect("UI font");
        assert_eq!(ui_font.heading.as_ref().unwrap().rasterized, 0, "DISPLAY heading must initialize lazily");
        assert_eq!(ui_font.monospace.as_ref().unwrap().rasterized, 0, "monospace face must initialize lazily");

        let (ed_tx, ed_rx) = std::sync::mpsc::sync_channel(1);
        ed_tx.send(14.0).unwrap();
        let font = Font::startup(ed_rx).expect("editor font");
        assert_eq!(font.ligature_mask, 0, "startup must not block on synchronous ligature probing");
        assert!(font.ligature_probe.is_some());
        #[cfg(windows)]
        if std::path::Path::new(r"C:\Windows\Fonts\CascadiaMono.ttf").exists() {
            assert_eq!(font.family, "Cascadia Mono");
        }
    }

    #[test]
    fn ligature_byte_lut_matches_exact_pair_scan_for_all_byte_pairs() {
        let (mut font, _) = waiting_font(vec![]);
        for mask in [0u16, 1, 0b110, 0b101010101, (1u16 << CODE_LIGATURES.len()) - 1] {
            font.ligature_mask = mask;
            for a in 0u8..=255 {
                for b in 0u8..=255 {
                    let pair = [a, b];
                    let expected = CODE_LIGATURES
                        .iter()
                        .enumerate()
                        .any(|(i, target)| (mask & (1u16 << i)) != 0 && pair == **target);
                    assert_eq!(font.shapes_ligatures(&pair), expected, "pair=({a},{b}) mask={mask:#x}");
                }
            }
        }
    }

    #[test]
    fn unicode_and_ascii_tile_caches_evict_lru_partially() {
        let (mut font, _) = waiting_font(vec![]);
        // Fill unicode cache past 8 MiB with 1 MiB tiles.
        let one_mb_pixels = (1024 * 1024) / 4;
        for i in 0..8usize {
            let key = TileKey { text: format!("k{i}"), columns: 1, fg: 1, bg: 0 };
            font.accept(Tile { key, pixels: vec![i as u32; one_mb_pixels] });
        }
        // Touch k0 so it becomes the most recently used.
        let k0 = TileKey { text: "k0".into(), columns: 1, fg: 1, bg: 0 };
        assert!(font.unicode_tile(k0.clone(), 0).is_some());
        // Insert a 9th tile: evicts oldest entries (k1..), keeping k0 and k8.
        let k8 = TileKey { text: "k8".into(), columns: 1, fg: 1, bg: 0 };
        font.accept(Tile { key: k8.clone(), pixels: vec![8; one_mb_pixels] });
        assert!(font.unicode_bytes <= UNICODE_CACHE_BYTES);
        assert!(font.unicode.contains_key(&k0), "hot unicode tile survives partial LRU eviction");
        assert!(font.unicode.contains_key(&k8));
        assert!(!font.unicode.contains_key(&TileKey { text: "k1".into(), columns: 1, fg: 1, bg: 0 }));
        assert!(font.unicode.len() >= 2, "must not wipe entire cache on overflow");

        // ASCII tile cache caps at ASCII_TILE_LIMIT with partial LRU eviction.
        for i in 0..ASCII_TILE_LIMIT {
            font.tiles.insert((b'a', i as u32, 0), (i as u64 + 1, vec![0]));
        }
        font.tile_clock = ASCII_TILE_LIMIT as u64;
        // Touch entry 0 so it becomes newest.
        font.glyphs = vec![UiGlyph::default(); 95];
        let _ = font.tile(b'a', 0, 0);
        // Trigger insertion past cap.
        let _ = font.tile(b'b', 999_999, 0);
        assert!(font.tiles.len() <= ASCII_TILE_LIMIT);
        assert!(font.tiles.contains_key(&(b'a', 0, 0)), "hot ASCII tile survives LRU eviction");
        assert!(!font.tiles.contains_key(&(b'a', 1, 0)), "oldest ASCII tile is evicted");
    }
}

#[cfg(all(test, windows))]
mod color_glyph_tests {
    use super::*;
    #[test]
    fn emoji_retains_color_layers_instead_of_a_solid_coverage_disc() {
        let mut font = UiFont::load(24.0).expect("Windows UI font");
        font.prepare(std::iter::once('🙂'));
        let glyph = font.glyphs.get(&'🙂').unwrap();
        assert!(glyph.color, "emoji must use its color layers");
        let colors: std::collections::BTreeSet<_> =
            glyph.alpha.as_chunks::<4>().0.iter().filter(|p| p[3] > 200).map(|p| (p[0], p[1], p[2])).collect();
        assert!(colors.len() > 4, "facial details and face fill must not collapse into one color");
        let mut pixels = vec![0x202020; 64 * 48];
        font.draw(&mut pixels, 64, crate::Rect { x: 0, y: 0, w: 64, h: 48 }, 4, 32, "🙂", 0xffffff);
        assert!(
            pixels.iter().any(|p| ((*p >> 16) & 255) > 100 && ((*p >> 8) & 255) > 70 && (*p & 255) < 80),
            "face's warm color survives drawing"
        );
    }
}
