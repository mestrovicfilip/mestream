//! Drawing the overlay with SDL.
//!
//! SDL only fills plain rectangles, so rounded shapes are built from one
//! thin rectangle per row of pixels. Text is rendered once per distinct line
//! and kept, since rendering it again every frame would be slow on a TV.

use super::sdl::{Face, Picture, PixelRect, Sdl};
use crate::overlay::{Align, Canvas, Colour, Font, Rect};
use anyhow::Result;
use std::collections::HashMap;
use std::ffi::CStr;
use std::rc::Rc;

const REGULAR: &CStr = c"/usr/share/fonts/LG_Smart_UI-Regular.ttf";
const BOLD: &CStr = c"/usr/share/fonts/LG_Smart_UI-SemiBold.ttf";
const MONO: &CStr = c"/usr/share/fonts/DroidSansMono.ttf";
/// The TV's font draws a little larger than the Windows one at the same size.
const FONT_SCALE: f32 = 0.92;
/// Rendered lines kept before the oldest are thrown away.
const KEPT_LINES: usize = 200;

pub struct SdlCanvas {
    sdl: Rc<Sdl>,
    unit: f32,
    faces: HashMap<Font, Option<Face>>,
    lines: HashMap<(Font, String), Picture>,
}

/// How far the edge of a rounded corner is from the side of its rectangle,
/// on the row of pixels `row` below the top of the corner.
fn corner_inset(radius: f32, row: f32) -> f32 {
    let up = radius - row - 0.5;
    if up <= 0.0 { 0.0 } else { radius - (radius * radius - up * up).max(0.0).sqrt() }
}

/// The rows of a rounded rectangle as (y, left, right), top to bottom.
fn rows(rect: &Rect, radius: f32) -> Vec<(i32, f32, f32)> {
    let radius = radius.min(rect.width() / 2.0).min((rect.bottom - rect.top) / 2.0).max(0.0);
    let (top, bottom) = (rect.top.round() as i32, rect.bottom.round() as i32);
    (top..bottom)
        .map(|y| {
            let from_top = (y - top) as f32;
            let from_bottom = (bottom - 1 - y) as f32;
            let inset = corner_inset(radius, from_top.min(from_bottom));
            (y, rect.left + inset, rect.right - inset)
        })
        .collect()
}

fn span(y: i32, left: f32, right: f32) -> Option<PixelRect> {
    let (x, end) = (left.round() as i32, right.round() as i32);
    (end > x).then_some(PixelRect { x, y, w: end - x, h: 1 })
}

fn pixels(rect: &Rect) -> PixelRect {
    let (x, y) = (rect.left.round() as i32, rect.top.round() as i32);
    PixelRect { x, y, w: rect.right.round() as i32 - x, h: rect.bottom.round() as i32 - y }
}

impl SdlCanvas {
    pub fn new(sdl: Rc<Sdl>) -> Self {
        Self { sdl, unit: 0.0, faces: HashMap::new(), lines: HashMap::new() }
    }

    fn forget_lines(&mut self) {
        for (_, picture) in self.lines.drain() {
            self.sdl.free(picture);
        }
    }

    fn face(&mut self, font: Font) -> Option<Face> {
        let (sdl, unit) = (&self.sdl, self.unit);
        *self.faces.entry(font).or_insert_with(|| {
            let style = font.style();
            let file = if style.mono { MONO } else if style.bold { BOLD } else { REGULAR };
            sdl.font(file, (style.size * unit * FONT_SCALE).round() as i32)
        })
    }

    /// The text with characters this font cannot draw replaced by ones it can.
    fn drawable(&self, face: Face, text: &str) -> String {
        text.chars()
            .map(|character| match character {
                c if c.is_ascii() || self.sdl.can_draw(face, c) => c,
                '\u{2009}' => ' ',
                '\u{2715}' => 'x',
                '\u{2212}' => '-',
                _ => '?',
            })
            .collect()
    }

    /// The rendered picture of one line, made on first use.
    fn line(&mut self, font: Font, face: Face, text: &str) -> Option<Picture> {
        let key = (font, text.to_owned());
        if let Some(picture) = self.lines.get(&key) {
            return Some(*picture);
        }
        if self.lines.len() >= KEPT_LINES {
            self.forget_lines();
        }
        let picture = self.sdl.render(face, text)?;
        self.lines.insert(key, picture);
        Some(picture)
    }

    /// Breaks text into lines no wider than `width` pixels.
    fn wrapped(&self, face: Face, text: &str, width: i32) -> Vec<String> {
        let mut lines = Vec::new();
        for paragraph in text.split('\n') {
            let mut line = String::new();
            for word in paragraph.split_whitespace() {
                let longer = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
                if !line.is_empty() && self.sdl.width_of(face, &longer) > width {
                    lines.push(std::mem::replace(&mut line, word.to_owned()));
                } else {
                    line = longer;
                }
            }
            lines.push(line);
        }
        lines
    }
}

impl Canvas for SdlCanvas {
    fn begin(&mut self, unit: f32, clear: bool) -> Result<()> {
        if (unit - self.unit).abs() > 0.01 {
            // Another size of everything: the fonts and rendered lines no longer fit.
            self.unit = unit;
            self.faces.clear();
            self.forget_lines();
        }
        // Black when there is no video; otherwise see-through, so the video shows.
        self.sdl.wipe(0.0, 0.0, 0.0, if clear { 1.0 } else { 0.0 });
        Ok(())
    }

    fn fill(&mut self, rect: &Rect, radius: f32, colour: Colour) {
        let spans: Vec<PixelRect> = if radius <= 0.0 {
            vec![pixels(rect)]
        } else {
            rows(rect, radius).into_iter().filter_map(|(y, left, right)| span(y, left, right)).collect()
        };
        self.sdl.fill(&spans, colour.r, colour.g, colour.b, colour.a);
    }

    fn outline(&mut self, rect: &Rect, radius: f32, colour: Colour, width: f32) {
        let width = width.max(1.0);
        let inner = rect.inset(width);
        let inner_rows = rows(&inner, (radius - width).max(0.0));
        let mut spans = Vec::new();
        for (y, left, right) in rows(rect, radius) {
            match inner_rows.iter().find(|(inner_y, _, _)| *inner_y == y) {
                // Beside the hole in the middle: a piece on each side.
                Some(&(_, inner_left, inner_right)) => {
                    spans.extend(span(y, left, inner_left));
                    spans.extend(span(y, inner_right, right));
                }
                // Above or below it: the whole row.
                None => spans.extend(span(y, left, right)),
            }
        }
        self.sdl.fill(&spans, colour.r, colour.g, colour.b, colour.a);
    }

    fn text(&mut self, text: &str, font: Font, rect: &Rect, colour: Colour) {
        if text.is_empty() || colour.a <= 0.0 {
            return;
        }
        let Some(face) = self.face(font) else { return };
        let style = font.style();
        let text = self.drawable(face, text);
        let width = rect.width().round() as i32;
        let lines = if style.wrap { self.wrapped(face, &text, width) } else { vec![text] };
        let pictures: Vec<Picture> = lines.iter().filter_map(|line| self.line(font, face, line)).collect();
        let Some(line_height) = pictures.first().map(|picture| picture.height) else { return };

        let block_height = line_height * pictures.len() as i32;
        let mut y = ((rect.top + rect.bottom) / 2.0).round() as i32 - block_height / 2;
        let tint = (colour.r, colour.g, colour.b, colour.a);
        let within = pixels(rect);
        for picture in pictures {
            let x = match style.align {
                Align::Lead => rect.left.round() as i32,
                Align::Centre => ((rect.left + rect.right) / 2.0).round() as i32 - picture.width / 2,
                Align::Trail => rect.right.round() as i32 - picture.width,
            };
            self.sdl.draw(picture, x, y, tint, &within);
            y += line_height;
        }
    }

    fn end(&mut self) -> Result<()> {
        self.sdl.show();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rounded_rectangle_is_narrowest_at_its_top_and_bottom_rows() {
        let rect = Rect { left: 0.0, top: 0.0, right: 100.0, bottom: 40.0 };
        let rows = rows(&rect, 10.0);
        assert_eq!(rows.len(), 40);
        let width = |row: usize| rows[row].2 - rows[row].1;
        assert!(width(0) < width(5) && width(5) < width(20));
        assert_eq!(width(20), 100.0, "full width away from the corners");
        assert_eq!(width(0), width(39), "top and bottom mirror each other");
    }

    #[test]
    fn square_corners_have_no_inset() {
        assert_eq!(corner_inset(0.0, 0.0), 0.0);
        assert_eq!(corner_inset(8.0, 20.0), 0.0);
    }
}
