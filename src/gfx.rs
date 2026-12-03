//! Small drawing helpers over AppKit. All of them draw into the current
//! view, so call them only while a view is drawing.

use std::collections::HashMap;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{
    NSBezierPath, NSBitmapImageRep, NSColor, NSCompositingOperation, NSDeviceRGBColorSpace, NSFont, NSFontAttributeName, NSFontManager, NSFontTraitMask, NSFontWeightBold,
    NSFontWeightRegular, NSForegroundColorAttributeName, NSGradient, NSLayoutManager, NSLigatureAttributeName,
    NSGraphicsContext, NSStringDrawing, NSWindingRule, NSWorkspace,
};
use objc2_foundation::{NSDictionary, NSNumber, NSPoint, NSRect, NSSize, NSString};

/// Red, green, blue, alpha; each 0 to 1.
pub type Rgba = (f64, f64, f64, f64);

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

pub fn contains(r: &NSRect, x: f64, y: f64) -> bool {
    x >= r.origin.x && x < r.origin.x + r.size.width && y >= r.origin.y && y < r.origin.y + r.size.height
}

fn color(c: Rgba) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(c.0, c.1, c.2, c.3)
}

pub fn fill(r: NSRect, c: Rgba) {
    if c.3 <= 0.0 {
        return;
    }
    color(c).setFill();
    NSBezierPath::fillRect(r);
}

pub fn oval(r: NSRect, c: Rgba) {
    color(c).setFill();
    NSBezierPath::bezierPathWithOvalInRect(r).fill();
}

pub fn oval_outline(r: NSRect, c: Rgba) {
    let path = NSBezierPath::bezierPathWithOvalInRect(rect(
        r.origin.x + 0.5,
        r.origin.y + 0.5,
        r.size.width - 1.0,
        r.size.height - 1.0,
    ));
    path.setLineWidth(1.0);
    color(c).setStroke();
    path.stroke();
}

/// Eight-toothed cog centred on (cx, cy) with outer radius `r`.
pub fn cog(cx: f64, cy: f64, r: f64, c: Rgba) {
    let path = NSBezierPath::bezierPath();
    let root = r * 0.72;
    let at = |radius: f64, degrees: f64| {
        let rad = degrees.to_radians();
        NSPoint::new(cx + radius * rad.cos(), cy + radius * rad.sin())
    };
    for tooth in 0..8 {
        let mid = tooth as f64 * 45.0;
        let corners = [(root, -15.0), (r, -9.0), (r, 9.0), (root, 15.0)];
        for (k, (radius, offset)) in corners.into_iter().enumerate() {
            let point = at(radius, mid + offset);
            if tooth == 0 && k == 0 {
                path.moveToPoint(point);
            } else {
                path.lineToPoint(point);
            }
        }
    }
    path.closePath();
    let hole = r * 0.34;
    path.appendBezierPathWithOvalInRect(rect(cx - hole, cy - hole, hole * 2.0, hole * 2.0));
    path.setWindingRule(NSWindingRule::EvenOdd);
    color(c).setFill();
    path.fill();
}

/// One-pixel outline just inside `r`.
pub fn outline(r: NSRect, c: Rgba) {
    let (x, y, w, h) = (r.origin.x, r.origin.y, r.size.width, r.size.height);
    fill(rect(x, y, w, 1.0), c);
    fill(rect(x, y + h - 1.0, w, 1.0), c);
    fill(rect(x, y + 1.0, 1.0, h - 2.0), c);
    fill(rect(x + w - 1.0, y + 1.0, 1.0, h - 2.0), c);
}

/// Gradient running top to bottom, or left to right when `across`.
pub fn gradient(r: NSRect, from: Rgba, to: Rgba, across: bool) {
    let g = NSGradient::initWithStartingColor_endingColor(NSGradient::alloc(), &color(from), &color(to));
    if let Some(g) = g {
        g.drawInRect_angle(r, if across { 0.0 } else { 90.0 });
    }
}

pub fn line(x1: f64, y1: f64, x2: f64, y2: f64, width: f64, c: Rgba) {
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(NSPoint::new(x1, y1));
    path.lineToPoint(NSPoint::new(x2, y2));
    path.setLineWidth(width);
    color(c).setStroke();
    path.stroke();
}

/// Folder icon centred on (cx, cy).
pub fn folder(cx: f64, cy: f64, c: Rgba) {
    fill(rect(cx - 7.0, cy - 6.0, 6.0, 3.0), c);
    fill(rect(cx - 7.0, cy - 4.0, 14.0, 10.0), c);
}

/// Where the app with this bundle identifier is installed.
pub fn app_path(bundle_id: &str) -> Option<String> {
    let app = NSWorkspace::sharedWorkspace().URLForApplicationWithBundleIdentifier(&NSString::from_str(bundle_id))?;
    Some(app.path()?.to_string())
}

/// The coloured shape from an app's icon, without the tile behind it,
/// redrawn in one colour.
pub fn app_glyph(app: &str, c: Rgba) -> Option<Retained<NSBitmapImageRep>> {
    const SIZE: isize = 64;
    let bitmap = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), std::ptr::null_mut(), SIZE, SIZE, 8, 4, true, false, NSDeviceRGBColorSpace, SIZE * 4, 32,
        )
    }?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap).as_deref());
    let icon = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(app));
    icon.drawInRect(rect(0.0, 0.0, SIZE as f64, SIZE as f64));
    NSGraphicsContext::restoreGraphicsState_class();
    let pixels = unsafe { std::slice::from_raw_parts_mut(bitmap.bitmapData(), (SIZE * SIZE * 4) as usize) };
    for p in pixels.chunks_exact_mut(4) {
        // Only colourful pixels are kept: the white tile and its shadow drop out.
        let spread = p[..3].iter().max()? - p[..3].iter().min()?;
        let alpha = (spread as f64 * 1.6).min(255.0) * c.3;
        p.copy_from_slice(&[(c.0 * alpha) as u8, (c.1 * alpha) as u8, (c.2 * alpha) as u8, alpha as u8]);
    }
    Some(bitmap)
}

pub fn image(image: &NSBitmapImageRep, r: NSRect) {
    let whole = rect(0.0, 0.0, 0.0, 0.0);
    let over = NSCompositingOperation::SourceOver;
    unsafe { image.drawInRect_fromRect_operation_fraction_respectFlipped_hints(r, whole, over, 1.0, true, None) };
}

/// Angle-bracket code icon centred on (cx, cy).
pub fn code(cx: f64, cy: f64, c: Rgba) {
    for side in [-1.0, 1.0] {
        line(cx + side * 3.5, cy - 4.5, cx + side * 8.0, cy, 1.4, c);
        line(cx + side * 8.0, cy, cx + side * 3.5, cy + 4.5, 1.4, c);
    }
    line(cx + 1.5, cy - 6.0, cx - 1.5, cy + 6.0, 1.4, c);
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Face {
    Regular,
    Bold,
    Italic,
    BoldItalic,
    Ui,
    UiBold,
    /// Prompt icons that the main font lacks.
    Symbols,
}

type Attrs = NSDictionary<NSString, AnyObject>;

pub struct Fonts {
    faces: [Retained<NSFont>; 7],
    cache: HashMap<(Face, [u8; 4]), Retained<Attrs>>,
    /// Size of one terminal cell.
    pub cw: f64,
    pub ch: f64,
}

impl Fonts {
    pub fn new(size: f64) -> Fonts {
        let mtm = MainThreadMarker::new().expect("fonts are made on the main thread");
        let (regular, bold) = unsafe {
            (
                NSFont::monospacedSystemFontOfSize_weight(size, NSFontWeightRegular),
                NSFont::monospacedSystemFontOfSize_weight(size, NSFontWeightBold),
            )
        };
        let manager = NSFontManager::sharedFontManager(mtm);
        let italic = manager.convertFont_toHaveTrait(&regular, NSFontTraitMask::ItalicFontMask);
        let bold_italic = manager.convertFont_toHaveTrait(&bold, NSFontTraitMask::ItalicFontMask);
        let ui = NSFont::fontWithName_size(&NSString::from_str("Lucida Grande"), 12.0)
            .unwrap_or_else(|| NSFont::systemFontOfSize(12.0));
        let ui_bold = NSFont::fontWithName_size(&NSString::from_str("Lucida Grande Bold"), 12.0)
            .unwrap_or_else(|| NSFont::boldSystemFontOfSize(12.0));
        let names: Vec<String> = manager.availableFonts().iter().map(|n| n.to_string()).collect();
        let symbols = ["Nerd Font Mono", "Nerd", "Powerline"]
            .iter()
            .find_map(|part| names.iter().find(|n| n.contains(part)))
            .and_then(|name| NSFont::fontWithName_size(&NSString::from_str(name), size))
            .unwrap_or_else(|| regular.clone());
        let ch = NSLayoutManager::new().defaultLineHeightForFont(&regular).ceil();
        let mut fonts =
            Fonts { faces: [regular, bold, italic, bold_italic, ui, ui_bold, symbols], cache: HashMap::new(), cw: 8.0, ch };
        fonts.cw = fonts.width("MMMMMMMMMMMMMMMMMMMM", Face::Regular) / 20.0;
        fonts
    }

    fn attrs(&mut self, face: Face, c: Rgba) -> Retained<Attrs> {
        let key = (face, [c.0, c.1, c.2, c.3].map(|v| (v * 255.0).round() as u8));
        if let Some(found) = self.cache.get(&key) {
            return found.clone();
        }
        if self.cache.len() > 2000 {
            self.cache.clear();
        }
        let font = &self.faces[face as usize];
        let col = color(c);
        let no_ligatures = NSNumber::new_i32(0);
        let made: Retained<Attrs> = unsafe {
            NSDictionary::from_slices(
                &[NSFontAttributeName, NSForegroundColorAttributeName, NSLigatureAttributeName],
                &[&***font as &AnyObject, &***col, &***no_ligatures],
            )
        };
        self.cache.insert(key, made.clone());
        made
    }

    pub fn draw(&mut self, text: &str, x: f64, y: f64, face: Face, c: Rgba) {
        let attrs = self.attrs(face, c);
        unsafe { NSString::from_str(text).drawAtPoint_withAttributes(NSPoint::new(x, y), Some(&attrs)) };
    }

    pub fn width(&mut self, text: &str, face: Face) -> f64 {
        let attrs = self.attrs(face, (0.0, 0.0, 0.0, 1.0));
        unsafe { NSString::from_str(text).sizeWithAttributes(Some(&attrs)).width }
    }

    /// Shortens `text` with an ellipsis until it fits in `max` points.
    pub fn fit(&mut self, text: &str, max: f64, face: Face) -> String {
        if self.width(text, face) <= max {
            return text.to_string();
        }
        let mut chars: Vec<char> = text.chars().collect();
        while !chars.is_empty() {
            chars.pop();
            let candidate: String = chars.iter().collect::<String>() + "…";
            if self.width(&candidate, face) <= max {
                return candidate;
            }
        }
        String::new()
    }
}

/// Draws a line-drawing or block character to fill its cell exactly.
/// Returns false for characters it doesn't cover.
pub fn draw_box(c: char, r: NSRect, col: Rgba) -> bool {
    let (x, y, w, h) = (r.origin.x, r.origin.y, r.size.width, r.size.height);
    let code = c as u32;
    let part = |x0: f64, y0: f64, x1: f64, y1: f64, alpha: f64| {
        let snap = |v: f64| (v * 2.0).round() / 2.0;
        let (ax, ay, bx, by) = (snap(x + w * x0), snap(y + h * y0), snap(x + w * x1), snap(y + h * y1));
        fill(rect(ax, ay, bx - ax, by - ay), (col.0, col.1, col.2, col.3 * alpha));
    };
    match code {
        0x2580 => part(0.0, 0.0, 1.0, 0.5, 1.0),
        0x2581..=0x2588 => part(0.0, 1.0 - (code - 0x2580) as f64 / 8.0, 1.0, 1.0, 1.0),
        0x2589..=0x258f => part(0.0, 0.0, (0x2590 - code) as f64 / 8.0, 1.0, 1.0),
        0x2590 => part(0.5, 0.0, 1.0, 1.0, 1.0),
        0x2591..=0x2593 => part(0.0, 0.0, 1.0, 1.0, (code - 0x2590) as f64 * 0.25),
        0x2594 => part(0.0, 0.0, 1.0, 0.125, 1.0),
        0x2595 => part(0.875, 0.0, 1.0, 1.0, 1.0),
        0x2596..=0x259f => {
            // Quarters: 1 upper left, 2 upper right, 4 lower left, 8 lower right.
            let mask = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][(code - 0x2596) as usize];
            for (bit, qx, qy) in [(1, 0.0, 0.0), (2, 0.5, 0.0), (4, 0.0, 0.5), (8, 0.5, 0.5)] {
                if mask & bit != 0 {
                    part(qx, qy, qx + 0.5, qy + 0.5, 1.0);
                }
            }
        }
        _ => {
            let Some([up, right, down, left]) = box_arms(code) else { return false };
            let t = |weight: f64| weight * (h / 16.0).round().max(1.0);
            let thick = t(up.max(right).max(down).max(left));
            let mx = ((x + (w - thick) / 2.0) * 2.0).round() / 2.0;
            let my = ((y + (h - thick) / 2.0) * 2.0).round() / 2.0;
            let arm = |r: NSRect| fill(r, col);
            if up > 0.0 {
                arm(rect(mx + (thick - t(up)) / 2.0, y, t(up), my - y + thick));
            }
            if down > 0.0 {
                arm(rect(mx + (thick - t(down)) / 2.0, my, t(down), y + h - my));
            }
            if left > 0.0 {
                arm(rect(x, my + (thick - t(left)) / 2.0, mx - x + thick, t(left)));
            }
            if right > 0.0 {
                arm(rect(mx, my + (thick - t(right)) / 2.0, x + w - mx, t(right)));
            }
        }
    }
    true
}

/// Line weights towards up, right, down and left for a box character:
/// 0 none, 1 light, 2 heavy. Dashed and double lines are drawn as plain ones.
fn box_arms(code: u32) -> Option<[f64; 4]> {
    let heavy = matches!(
        code,
        0x2501 | 0x2503 | 0x250f | 0x2513 | 0x2517 | 0x251b | 0x2523 | 0x252b | 0x2533 | 0x253b | 0x254b
            | 0x2578..=0x257b
    );
    let (u, r, d, l) = match code {
        0x2500 | 0x2501 | 0x2504 | 0x2505 | 0x2508 | 0x2509 | 0x254c | 0x254d | 0x2550 | 0x257c | 0x257e => {
            (0, 1, 0, 1)
        }
        0x2502 | 0x2503 | 0x2506 | 0x2507 | 0x250a | 0x250b | 0x254e | 0x254f | 0x2551 | 0x257d | 0x257f => {
            (1, 0, 1, 0)
        }
        0x250c..=0x250f | 0x2552..=0x2554 | 0x256d => (0, 1, 1, 0),
        0x2510..=0x2513 | 0x2555..=0x2557 | 0x256e => (0, 0, 1, 1),
        0x2514..=0x2517 | 0x2558..=0x255a | 0x2570 => (1, 1, 0, 0),
        0x2518..=0x251b | 0x255b..=0x255d | 0x256f => (1, 0, 0, 1),
        0x251c..=0x2523 | 0x255e..=0x2560 => (1, 1, 1, 0),
        0x2524..=0x252b | 0x2561..=0x2563 => (1, 0, 1, 1),
        0x252c..=0x2533 | 0x2564..=0x2566 => (0, 1, 1, 1),
        0x2534..=0x253b | 0x2567..=0x2569 => (1, 1, 0, 1),
        0x253c..=0x254b | 0x256a..=0x256c => (1, 1, 1, 1),
        0x2574 | 0x2578 => (0, 0, 0, 1),
        0x2575 | 0x2579 => (1, 0, 0, 0),
        0x2576 | 0x257a => (0, 1, 0, 0),
        0x2577 | 0x257b => (0, 0, 1, 0),
        _ => return None,
    };
    let w = if heavy { 2.0 } else { 1.0 };
    Some([u as f64 * w, r as f64 * w, d as f64 * w, l as f64 * w])
}
