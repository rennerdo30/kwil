//! Trusted repository SVGs, compiled at build time and rasterized once per DPI.
use super::*;
use std::{cell::RefCell, collections::VecDeque};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Icon {
    Close,
    Back,
    Forward,
    Up,
    Down,
    Check,
    Open,
    Save,
    Undo,
    Redo,
    GoTo,
    Settings,
    Markdown,
    Split,
    Text,
    File,
    Sun,
    Moon,
    Search,
    Cut,
    Copy,
    Paste,
    Filter,
    Keyboard,
    Sliders,
    SelectAll,
    Plus,
    Minimize,
    Maximize,
    Restore,
    Refresh,
    Monitor,
}
const ALL: &[Icon] = &[
    Icon::Close,
    Icon::Back,
    Icon::Forward,
    Icon::Up,
    Icon::Down,
    Icon::Check,
    Icon::Open,
    Icon::Save,
    Icon::Undo,
    Icon::Redo,
    Icon::GoTo,
    Icon::Settings,
    Icon::Markdown,
    Icon::Split,
    Icon::Text,
    Icon::File,
    Icon::Sun,
    Icon::Moon,
    Icon::Search,
    Icon::Cut,
    Icon::Copy,
    Icon::Paste,
    Icon::Filter,
    Icon::Keyboard,
    Icon::Sliders,
    Icon::SelectAll,
    Icon::Plus,
    Icon::Minimize,
    Icon::Maximize,
    Icon::Restore,
    Icon::Refresh,
    Icon::Monitor,
];
#[derive(Clone, Copy)]
enum Primitive {
    Line([f32; 4]),
    Circle([f32; 3]),
}
include!(concat!(env!("OUT_DIR"), "/svg_icons.rs"));
struct Mask {
    icon: Icon,
    size: usize,
    alpha: Vec<u8>,
}
#[derive(Default)]
struct Cache {
    masks: VecDeque<Mask>,
    bytes: usize,
}
thread_local! {static CACHE:RefCell<Cache>=RefCell::new(Cache::default());}
const LIMIT: usize = 1 << 20;
fn distance(p: (f32, f32), shape: Primitive) -> f32 {
    match shape {
        Primitive::Line([ax, ay, bx, by]) => {
            let (dx, dy) = (bx - ax, by - ay);
            let length = dx * dx + dy * dy;
            let t = if length > 0. { ((p.0 - ax) * dx + (p.1 - ay) * dy) / length } else { 0. }.clamp(0., 1.);
            ((p.0 - ax - t * dx).powi(2) + (p.1 - ay - t * dy).powi(2)).sqrt()
        }
        Primitive::Circle([x, y, r]) => (((p.0 - x).powi(2) + (p.1 - y).powi(2)).sqrt() - r).abs(),
    }
}
fn raster(icon: Icon, size: usize) -> Vec<u8> {
    let mut mask = vec![0; size * size];
    let shapes = geometry(icon);
    let px_per_unit = size as f32 / 24.0;
    // Nominal stroke is 1.75 SVG units (half-width 0.875). At <= 16 px, clamp
    // to a minimum ~1.15 px physical stroke so thin chevrons stay crisp.
    let half_w = if size <= 16 { 0.875_f32.max(0.575 / px_per_unit) } else { 0.875 };
    for y in 0..size {
        let py = (y as f32 + 0.5) / px_per_unit;
        for x in 0..size {
            let px = (x as f32 + 0.5) / px_per_unit;
            let min_d = shapes.iter().map(|shape| distance((px, py), *shape)).fold(f32::INFINITY, f32::min);
            let coverage = (0.5 - (min_d - half_w) * px_per_unit).clamp(0.0, 1.0);
            mask[y * size + x] = (coverage * 255.0).round() as u8;
        }
    }
    mask
}
impl Cache {
    fn get(&mut self, icon: Icon, size: usize) -> &Mask {
        if let Some(index) = self.masks.iter().position(|m| m.icon == icon && m.size == size) {
            let value = self.masks.remove(index).unwrap();
            self.masks.push_back(value);
        } else {
            while self.bytes + size * size > LIMIT || self.masks.len() >= ALL.len() * 2 {
                if let Some(old) = self.masks.pop_front() {
                    self.bytes -= old.alpha.len();
                } else {
                    break;
                }
            }
            let alpha = raster(icon, size);
            self.bytes += alpha.len();
            self.masks.push_back(Mask { icon, size, alpha });
        }
        self.masks.back().unwrap()
    }
}
pub(super) fn draw(buf: &mut [u32], stride: usize, icon: Icon, center: (f32, f32), size: usize, color: u32) {
    if stride == 0 || size == 0 {
        return;
    }
    let size = size.min(256);
    let left = (center.0 - size as f32 / 2.).round() as i64;
    let top = (center.1 - size as f32 / 2.).round() as i64;
    let rows = buf.len() / stride;
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let mask = cache.get(icon, size);
        for y in 0..size {
            let py = top + y as i64;
            if py < 0 || py >= rows as i64 {
                continue;
            }
            for x in 0..size {
                let px = left + x as i64;
                if px < 0 || px >= stride as i64 {
                    continue;
                }
                let alpha = mask.alpha[y * size + x];
                if alpha > 0 {
                    let pixel = &mut buf[py as usize * stride + px as usize];
                    *pixel = chrome::mix(*pixel, color, alpha);
                }
            }
        }
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn svg_masks_are_distinct_scaled_clipped_and_cache_bounded() {
        let mut cache = Cache::default();
        let mut hashes = Vec::new();
        for icon in [
            Icon::Close,
            Icon::Open,
            Icon::Save,
            Icon::Search,
            Icon::Undo,
            Icon::Redo,
            Icon::Settings,
            Icon::Markdown,
            Icon::Split,
            Icon::Text,
            Icon::Keyboard,
            Icon::Sliders,
            Icon::SelectAll,
            Icon::Plus,
            Icon::Minimize,
            Icon::Maximize,
            Icon::Restore,
            Icon::Refresh,
            Icon::Monitor,
        ] {
            let mask = cache.get(icon, 24);
            assert!(mask.alpha.iter().any(|a| *a > 0));
            hashes.push(mask.alpha.clone());
        }
        for (i, a) in hashes.iter().enumerate() {
            for b in &hashes[i + 1..] {
                assert_ne!(a, b);
            }
        }
        for size in [16, 24, 32, 48, 64, 96, 128, 256] {
            cache.get(Icon::Search, size);
            assert!(cache.bytes <= LIMIT && cache.masks.len() <= ALL.len() * 2);
        }
        let mut pixels = vec![0x101010; 49];
        draw(&mut pixels, 7, Icon::Search, (0., 0.), 32, 0xffffff);
        assert_eq!(pixels.len(), 49);
    }

    #[test]
    fn analytic_sdf_produces_smooth_alpha_and_crisp_small_chevrons() {
        let search = raster(Icon::Search, 24);
        let levels: std::collections::BTreeSet<u8> = search.iter().copied().collect();
        assert!(levels.len() > 8, "expected smooth SDF AA levels at 24px, got {}", levels.len());
        let gear = raster(Icon::Settings, 32);
        let gear_levels: std::collections::BTreeSet<u8> = gear.iter().copied().collect();
        assert!(gear_levels.len() > 16, "expected smooth SDF AA levels at 32px, got {}", gear_levels.len());

        for size in [10, 12, 14] {
            for icon in [Icon::Up, Icon::Down, Icon::Back, Icon::Forward] {
                let mask = raster(icon, size);
                let peak = mask.iter().copied().max().unwrap_or(0);
                assert!(peak >= 180, "{icon:?} at {size}px should stay crisp, peak={peak}");
            }
        }
    }

    #[test]
    fn settings_gear_is_symmetric() {
        let size = 32;
        let mask = raster(Icon::Settings, size);
        for y in 0..size {
            for x in 0..size {
                let a = mask[y * size + x] as i16;
                let mx = mask[y * size + (size - 1 - x)] as i16;
                let my = mask[(size - 1 - y) * size + x] as i16;
                assert!((a - mx).abs() <= 2, "horizontal asymmetry at ({x},{y}): {a} vs {mx}");
                assert!((a - my).abs() <= 2, "vertical asymmetry at ({x},{y}): {a} vs {my}");
            }
        }
    }

    #[test]
    fn draw_rounds_center_offset_instead_of_flooring() {
        let mut pixels = vec![0; 10 * 10];
        // Center 4.9 with size 2 -> (4.9 - 1.0) = 3.9 -> rounds to 4 (floor would give 3).
        draw(&mut pixels, 10, Icon::Close, (4.9, 4.9), 2, 0xffffff);
        let col3 = (0..10).map(|y| pixels[y * 10 + 3]).max().unwrap_or(0);
        let col4 = (0..10).map(|y| pixels[y * 10 + 4]).max().unwrap_or(0);
        let col5 = (0..10).map(|y| pixels[y * 10 + 5]).max().unwrap_or(0);
        assert_eq!(col3, 0, "floor would spill into column 3");
        assert!(col4 > 0 && col5 > 0, "rounded placement fills columns 4..=5");
    }
}
