//! Turns `assets/logo-source.png` into the files the program uses.
//! Run it again only when the logo changes:
//!
//! `cargo run -p mixerlink-ui --example make_icons`
#![allow(clippy::print_stdout)]

use anyhow::{Context, Result, ensure};
use image::imageops::{FilterType, crop_imm, overlay, resize};
use image::{ImageFormat, Rgba, Rgba32FImage, RgbaImage};
use std::io::Cursor;
use std::path::Path;

const RED: [f32; 3] = [0.8, 0.0, 0.0];
/// The black notes become this light grey, so they show up on a dark window.
const LIGHT: [f32; 3] = [0.949, 0.953, 0.961];
/// Dark tile behind the logo in the .exe icon, so it also works on a light taskbar.
const TILE: [f32; 3] = [0.075, 0.078, 0.09];
/// How dark the "black" of the source file is (26 of 255).
const SOURCE_BLACK: f32 = 26.0;
const ICO_SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];

fn main() -> Result<()> {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let source = image::open(assets.join("logo-source.png"))
        .context("cannot read the logo")?
        .to_rgba8();
    let logo = cut_out(&source)?;

    save_png(&shrink(&logo, 256), &assets.join("logo-dark.png"))?;
    save_png(&tile(&logo, 256), &assets.join("icon-256.png"))?;
    let images: Vec<RgbaImage> = ICO_SIZES.iter().map(|s| tile(&logo, *s)).collect();
    std::fs::write(assets.join("mixerlink.ico"), ico(&images)?)?;
    println!("Wrote logo-dark.png, icon-256.png and mixerlink.ico");
    Ok(())
}

/// Removes the white background and returns a square with premultiplied colours
/// (colour times opacity), which is what makes shrinking come out without halos.
fn cut_out(source: &RgbaImage) -> Result<Rgba32FImage> {
    let mut out = Rgba32FImage::new(source.width(), source.height());
    let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
    for (x, y, pixel) in source.enumerate_pixels() {
        let [r, g, _, _] = pixel.0.map(f32::from);
        // Red ink has no green in it, so the missing green tells how much ink there is.
        let is_red = r - g > 0.4 * (255.0 - g);
        let (ink, colour) = if is_red {
            ((255.0 - g) / 255.0, RED)
        } else {
            ((255.0 - g) / (255.0 - SOURCE_BLACK), LIGHT)
        };
        let alpha = if ink < 0.03 { 0.0 } else { ink.min(1.0) };
        if alpha > 0.0 {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
        }
        let [r, g, b] = colour.map(|c| c * alpha);
        out.put_pixel(x, y, Rgba([r, g, b, alpha]));
    }
    ensure!(left < right && top < bottom, "the logo is empty");
    let (w, h) = (right - left + 1, bottom - top + 1);
    let side = w.max(h);
    let mut square = Rgba32FImage::new(side, side);
    let cropped = crop_imm(&out, left, top, w, h).to_image();
    overlay_at(&mut square, &cropped, (side - w) / 2, (side - h) / 2);
    Ok(square)
}

fn overlay_at(canvas: &mut Rgba32FImage, top: &Rgba32FImage, x: u32, y: u32) {
    for (px, py, pixel) in top.enumerate_pixels() {
        canvas.put_pixel(px + x, py + y, *pixel);
    }
}

fn shrink(logo: &Rgba32FImage, size: u32) -> RgbaImage {
    let small = resize(logo, size, size, FilterType::Lanczos3);
    RgbaImage::from_fn(size, size, |x, y| {
        let [r, g, b, a] = small.get_pixel(x, y).0;
        let a = a.clamp(0.0, 1.0);
        let plain = |c: f32| if a > 0.0 { c / a } else { 0.0 };
        Rgba([plain(r), plain(g), plain(b), a].map(to_byte))
    })
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn to_byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// The logo on a dark rounded square.
fn tile(logo: &Rgba32FImage, size: u32) -> RgbaImage {
    #[allow(clippy::cast_precision_loss)]
    let side = size as f32;
    let radius = side * 0.2;
    let mut canvas = RgbaImage::from_fn(size, size, |x, y| {
        #[allow(clippy::cast_precision_loss)]
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let dx = (radius - px).max(px - (side - radius)).max(0.0);
        let dy = (radius - py).max(py - (side - radius)).max(0.0);
        let alpha = (radius - dx.hypot(dy) + 0.5).clamp(0.0, 1.0);
        let [r, g, b] = TILE;
        Rgba([r, g, b, alpha].map(to_byte))
    });
    // Small icons get less empty border, otherwise the notes become too thin to see.
    let border = if size <= 32 { size / 16 } else { size / 8 };
    let art = shrink(logo, size - 2 * border);
    overlay(&mut canvas, &art, i64::from(border), i64::from(border));
    canvas
}

fn png(image: &RgbaImage) -> Result<Vec<u8>> {
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, ImageFormat::Png)?;
    Ok(bytes.into_inner())
}

fn save_png(image: &RgbaImage, path: &Path) -> Result<()> {
    std::fs::write(path, png(image)?).with_context(|| format!("cannot write {}", path.display()))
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
