//! Draws the MixerLink logo and writes the files the program and the README use.
//! The logo is two linked rings, and each ring is also a mixer knob with a pointer.
//! Run it again only when the logo changes:
//!
//! `cargo run -p mixerlink-ui --example make_icons`
#![allow(clippy::print_stdout)]

use anyhow::{Context, Result};
use egui::Color32;
use image::{ImageFormat, Rgba, RgbaImage};
use mixerlink_ui::theme::{ORANGE, SLATE};
use std::f32::consts::FRAC_1_SQRT_2;
use std::io::Cursor;
use std::path::Path;

/// All measures below are on a square board with this side.
const BOARD: f32 = 256.0;
const CENTRE: f32 = BOARD / 2.0;
const CORNER: f32 = 56.0;

type Colour = [u8; 3];
const fn rgb(colour: Color32) -> Colour {
    [colour.r(), colour.g(), colour.b()]
}
/// The colours of the program itself, so that the logo always fits it.
const TILE: Colour = rgb(ORANGE);
const LOWER: Colour = rgb(SLATE);
const UPPER: Colour = [0xFF, 0xFF, 0xFF];

/// Every pixel is the average of this many points in each direction, for smooth edges.
const POINTS: u32 = 16;
const ICO_SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

struct Design {
    /// From the middle of a ring to the middle of its line.
    radius: f32,
    line: f32,
    /// Distance between the middles of the two rings.
    apart: f32,
    /// Empty space beside a ring where it passes over the other one.
    gap: f32,
    pointer: Option<Pointer>,
}

/// The mark on a knob. It points to the upper left, away from the other ring.
struct Pointer {
    start: f32,
    end: f32,
    width: f32,
}

const FULL: Design = Design {
    radius: 54.0,
    line: 18.0,
    apart: 80.0,
    gap: 7.0,
    pointer: Some(Pointer {
        start: 12.0,
        end: 27.0,
        width: 16.0,
    }),
};
/// Thicker, for the taskbar and the top bar.
const BOLD: Design = Design {
    radius: 62.0,
    line: 22.0,
    apart: 92.0,
    gap: 9.0,
    pointer: Some(Pointer {
        start: 14.0,
        end: 26.0,
        width: 18.0,
    }),
};
/// At these sizes a pointer is only a smudge, so it is left out.
const TINY: Design = Design {
    radius: 60.0,
    line: 26.0,
    apart: 100.0,
    gap: 12.0,
    pointer: None,
};

fn main() -> Result<()> {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    write(&assets.join("logo.svg"), svg(&FULL).as_bytes())?;
    // Windows and the top bar shrink this one, so it is the thicker design.
    write(&assets.join("icon-256.png"), &png(&draw(&BOLD, 256))?)?;
    let images: Vec<RgbaImage> = ICO_SIZES
        .iter()
        .map(|size| draw(design_for(*size), *size))
        .collect();
    write(&assets.join("mixerlink.ico"), &ico(&images)?)?;
    println!("Wrote logo.svg, icon-256.png and mixerlink.ico");
    Ok(())
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes).with_context(|| format!("cannot write {}", path.display()))
}

const fn design_for(size: u32) -> &'static Design {
    match size {
        0..=24 => &TINY,
        25..=48 => &BOLD,
        _ => &FULL,
    }
}

impl Design {
    /// Middle of the lower left and of the upper right ring.
    fn middles(&self) -> [(f32, f32); 2] {
        let shift = self.apart * FRAC_1_SQRT_2 / 2.0;
        [
            (CENTRE - shift, CENTRE + shift),
            (CENTRE + shift, CENTRE - shift),
        ]
    }

    /// Colour of one point, or nothing outside the rounded tile.
    fn colour_at(&self, x: f32, y: f32) -> Option<Colour> {
        let straight = CENTRE - CORNER;
        let right = ((x - CENTRE).abs() - straight).max(0.0);
        let down = ((y - CENTRE).abs() - straight).max(0.0);
        if right.hypot(down) > CORNER {
            return None;
        }
        let [lower, upper] = self.middles();
        // The rings cross twice. The upper one is in front at the first crossing
        // and behind at the second, which is what makes them look linked.
        let upper_in_front = x + y < BOARD;
        let colour = if self.on_pointer(lower, x, y) {
            LOWER
        } else if self.on_pointer(upper, x, y) {
            UPPER
        } else if self.on_ring(lower, x, y, 0.0)
            && !(upper_in_front && self.on_ring(upper, x, y, self.gap))
        {
            LOWER
        } else if self.on_ring(upper, x, y, 0.0)
            && (upper_in_front || !self.on_ring(lower, x, y, self.gap))
        {
            UPPER
        } else {
            TILE
        };
        Some(colour)
    }

    fn on_ring(&self, middle: (f32, f32), x: f32, y: f32, margin: f32) -> bool {
        let from_middle = (x - middle.0).hypot(y - middle.1);
        (from_middle - self.radius).abs() <= self.line / 2.0 + margin
    }

    fn on_pointer(&self, middle: (f32, f32), x: f32, y: f32) -> bool {
        self.pointer.as_ref().is_some_and(|p| {
            // Turn the board so that the pointer lies flat, then measure from its middle line.
            let (left, up) = (middle.0 - x, middle.1 - y);
            let along = (left + up) * FRAC_1_SQRT_2;
            let across = (left - up) * FRAC_1_SQRT_2;
            (along - along.clamp(p.start, p.end)).hypot(across) <= p.width / 2.0
        })
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
fn draw(design: &Design, size: u32) -> RgbaImage {
    let step = BOARD / (size * POINTS) as f32;
    let place = |pixel: u32, point: u32| ((pixel * POINTS + point) as f32 + 0.5) * step;
    RgbaImage::from_fn(size, size, |x, y| {
        let (mut sum, mut hits) = ([0u32; 3], 0u32);
        for point in 0..POINTS * POINTS {
            let (px, py) = (place(x, point % POINTS), place(y, point / POINTS));
            if let Some(colour) = design.colour_at(px, py) {
                hits += 1;
                for (total, part) in sum.iter_mut().zip(colour) {
                    *total += u32::from(part);
                }
            }
        }
        let [r, g, b] = sum.map(|total| (total as f32 / hits.max(1) as f32).round() as u8);
        let alpha = hits as f32 / (POINTS * POINTS) as f32;
        Rgba([r, g, b, (alpha * 255.0).round() as u8])
    })
}

/// The same picture as shapes instead of pixels, so it stays sharp at every size.
fn svg(design: &Design) -> String {
    let hex = |[r, g, b]: Colour| format!("#{r:02X}{g:02X}{b:02X}");
    let ring = |(x, y): (f32, f32), colour: &str, width: f32, extra: &str| {
        let r = design.radius;
        format!(
            r#"<circle cx="{x:.2}" cy="{y:.2}" r="{r}" fill="none" stroke="{colour}" stroke-width="{width}"{extra}/>"#
        )
    };
    let pointer = |(x, y): (f32, f32), colour: &str| {
        design.pointer.as_ref().map_or_else(String::new, |p| {
            let [a, b] = [p.start, p.end].map(|v| v * FRAC_1_SQRT_2);
            let (x1, y1, x2, y2, width) = (x - a, y - a, x - b, y - b, p.width);
            format!(
                r#"<path d="M{x1:.2} {y1:.2}L{x2:.2} {y2:.2}" stroke="{colour}" stroke-width="{width}" stroke-linecap="round"/>"#
            )
        })
    };
    // Hides a ring beside the other one, but only in the half where it passes behind.
    let mask = |name: &str, half: &str, front: (f32, f32)| {
        let cut = ring(front, "#000", 2.0f32.mul_add(design.gap, design.line), "");
        format!(
            r##"<clipPath id="{name}-half"><path d="{half}"/></clipPath><mask id="{name}" maskUnits="userSpaceOnUse" x="0" y="0" width="{BOARD}" height="{BOARD}"><path d="M0 0H{BOARD}V{BOARD}H0Z" fill="#fff"/><g clip-path="url(#{name}-half)">{cut}</g></mask>"##
        )
    };
    let [lower, upper] = design.middles();
    let (tile, dark, white) = (hex(TILE), hex(LOWER), hex(UPPER));
    [
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {BOARD} {BOARD}" role="img" aria-label="MixerLink logo">"#
        ),
        mask("lower", &format!("M0 0H{BOARD}L0 {BOARD}Z"), upper),
        mask("upper", &format!("M{BOARD} 0V{BOARD}H0Z"), lower),
        format!(r#"<rect width="{BOARD}" height="{BOARD}" rx="{CORNER}" fill="{tile}"/>"#),
        ring(lower, &dark, design.line, r#" mask="url(#lower)""#),
        ring(upper, &white, design.line, r#" mask="url(#upper)""#),
        pointer(lower, &dark),
        pointer(upper, &white),
        "</svg>\n".to_owned(),
    ]
    .join("\n")
}

fn png(image: &RgbaImage) -> Result<Vec<u8>> {
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, ImageFormat::Png)?;
    Ok(bytes.into_inner())
}

/// Windows icon file: a small directory followed by one picture per size.
fn ico(images: &[RgbaImage]) -> Result<Vec<u8>> {
    let mut directory = Vec::new();
    let mut data = Vec::new();
    directory.extend([0u8, 0, 1, 0]);
    directory.extend(u16::try_from(images.len())?.to_le_bytes());
    let first = 6 + 16 * images.len();
    for image in images {
        // Windows expects uncompressed pictures for the small sizes.
        let picture = if image.width() >= 256 {
            png(image)?
        } else {
            bitmap(image)
        };
        // 0 means 256 in this format.
        let side = u8::try_from(image.width()).unwrap_or(0);
        directory.extend([side, side, 0, 0, 1, 0, 32, 0]);
        directory.extend(u32::try_from(picture.len())?.to_le_bytes());
        directory.extend(u32::try_from(first + data.len())?.to_le_bytes());
        data.extend(picture);
    }
    directory.extend(data);
    Ok(directory)
}

/// 32-bit bitmap, bottom row first, followed by an unused one-bit mask.
fn bitmap(image: &RgbaImage) -> Vec<u8> {
    let side = image.width();
    let mut out = Vec::new();
    out.extend(40u32.to_le_bytes());
    out.extend(side.to_le_bytes());
    out.extend((side * 2).to_le_bytes());
    out.extend([1u8, 0, 32, 0]);
    out.extend([0u8; 24]);
    for y in (0..side).rev() {
        for x in 0..side {
            let [r, g, b, a] = image.get_pixel(x, y).0;
            out.extend([b, g, r, a]);
        }
    }
    let mask_row = side.div_ceil(32) * 4;
    out.extend(std::iter::repeat_n(0u8, (mask_row * side) as usize));
    out
}
