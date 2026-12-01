//! The handful of shapes the overlay is drawn with. Each platform supplies
//! them its own way: Direct2D on Windows, SDL on an LG TV.

use super::geometry::Rect;
use super::prompt;
use anyhow::Result;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Colour {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    /// Opacity, 0 (see-through) to 1.
    pub a: f32,
}

/// Where a line of text sits in its rectangle, left to right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Lead,
    Centre,
    Trail,
}

/// The text styles the overlay uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Font {
    Title,
    Heading,
    Label,
    Value,
    Small,
    About,
    SmallCentred,
    Button,
    Tab,
    Glyph,
    Mono,
    Stats,
    Code,
    Message,
    Wordmark,
}

/// What a text style looks like.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontStyle {
    /// Fixed-width letters, for the log, the statistics and the sign-in code.
    pub mono: bool,
    pub bold: bool,
    /// Height in design units (see `geometry::unit`).
    pub size: f32,
    pub align: Align,
    /// Break long text over several lines instead of cutting it off.
    pub wrap: bool,
}

impl Font {
    pub const ALL: [Font; 15] = [
        Font::Title,
        Font::Heading,
        Font::Label,
        Font::Value,
        Font::Small,
        Font::About,
        Font::SmallCentred,
        Font::Button,
        Font::Tab,
        Font::Glyph,
        Font::Mono,
        Font::Stats,
        Font::Code,
        Font::Message,
        Font::Wordmark,
    ];

    pub fn style(self) -> FontStyle {
        use Align::{Centre, Lead, Trail};
        let (mono, bold, size, align, wrap) = match self {
            Font::Title => (false, true, 28.0, Lead, false),
            Font::Heading => (false, true, 26.0, Centre, false),
            Font::Label => (false, false, 18.0, Lead, false),
            Font::Value => (false, true, 18.0, Trail, false),
            Font::Small => (false, false, 14.0, Lead, false),
            Font::About => (false, false, 13.0, Lead, false),
            Font::SmallCentred => (false, false, 15.0, Centre, false),
            Font::Button => (false, true, 18.0, Centre, false),
            Font::Tab => (false, true, 15.0, Centre, false),
            Font::Glyph => (false, false, 26.0, Centre, false),
            Font::Mono => (true, false, 13.0, Centre, false),
            Font::Stats => (true, false, 13.0, Lead, false),
            Font::Code => (true, true, 44.0, Centre, false),
            Font::Message => (false, false, prompt::BODY_FONT, Centre, true),
            Font::Wordmark => (false, true, 13.0, Centre, false),
        };
        FontStyle { mono, bold, size, align, wrap }
    }
}

/// Something the overlay can be drawn on.
pub trait Canvas {
    /// Starts a frame. `unit` is the size of one design unit in pixels;
    /// `clear` means there is no video underneath, so start from black.
    fn begin(&mut self, unit: f32, clear: bool) -> Result<()>;
    /// A filled rectangle, with rounded corners if `radius` is above zero.
    fn fill(&mut self, rect: &Rect, radius: f32, colour: Colour);
    /// The border of a rounded rectangle, `width` pixels thick.
    fn outline(&mut self, rect: &Rect, radius: f32, colour: Colour, width: f32);
    /// Text, centred top to bottom in `rect` and cut off at its edges.
    fn text(&mut self, text: &str, font: Font, rect: &Rect, colour: Colour);
    /// Finishes the frame.
    fn end(&mut self) -> Result<()>;
}
