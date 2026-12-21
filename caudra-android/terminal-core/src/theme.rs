use alacritty_terminal::term::color::{COUNT, Colors};
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};

use crate::TerminalError;

pub(crate) const ANSI_COLORS: usize = 16;
const NORMAL_COLORS: usize = 8;
const CUBE_START: usize = 16;
const CUBE_SIDE: usize = 6;
const GRAY_START: usize = 232;
const GRAY_STEPS: usize = 24;
const DIM_FACTOR: f32 = 0.66;
const OPAQUE: u32 = 0xff00_0000;

const DEFAULT_FOREGROUND: u32 = 0xffd8_d8d8;
const DEFAULT_BACKGROUND: u32 = 0xff18_1818;
const DEFAULT_ANSI: [u32; ANSI_COLORS] = [
    0xff18_1818,
    0xffac_4242,
    0xff90_a959,
    0xfff4_bf75,
    0xff6a_9fb5,
    0xffaa_759f,
    0xff75_b5aa,
    0xffd8_d8d8,
    0xff6b_6b6b,
    0xffc5_5555,
    0xffaa_c474,
    0xfffe_ca88,
    0xff82_b8c8,
    0xffc2_8cb8,
    0xff93_d3c3,
    0xfff8_f8f8,
];

/// The colors a remote program names by index or role. Colors are ARGB; alpha is ignored.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Theme {
    pub foreground: u32,
    pub background: u32,
    /// The cursor color, or the foreground when absent.
    pub cursor: Option<u32>,
    /// The 16 ANSI colors: black, red, green, yellow, blue, magenta, cyan, white, then their bright variants.
    pub ansi: Vec<u32>,
    /// Draw bold text in the bright variant of its ANSI color.
    pub bold_is_bright: bool,
}

#[uniffi::export]
pub fn default_theme() -> Theme {
    Theme {
        foreground: DEFAULT_FOREGROUND,
        background: DEFAULT_BACKGROUND,
        cursor: None,
        ansi: DEFAULT_ANSI.to_vec(),
        bold_is_bright: true,
    }
}

pub(crate) struct Palette {
    colors: [Rgb; COUNT],
    bold_is_bright: bool,
}

impl Palette {
    pub(crate) fn new(theme: &Theme) -> Result<Self, TerminalError> {
        let ansi: [u32; ANSI_COLORS] = theme.ansi.as_slice().try_into().map_err(|_| {
            TerminalError::InvalidTheme(format!(
                "the theme has {} ANSI colors, expected {ANSI_COLORS}",
                theme.ansi.len()
            ))
        })?;
        let foreground = rgb(theme.foreground);
        let mut colors = [Rgb::default(); COUNT];
        for (index, argb) in ansi.iter().enumerate() {
            colors[index] = rgb(*argb);
        }
        for index in 0..CUBE_SIDE.pow(3) {
            let level = |step: usize| if step == 0 { 0 } else { (step * 40 + 55) as u8 };
            colors[CUBE_START + index] = Rgb {
                r: level(index / (CUBE_SIDE * CUBE_SIDE)),
                g: level(index / CUBE_SIDE % CUBE_SIDE),
                b: level(index % CUBE_SIDE),
            };
        }
        for step in 0..GRAY_STEPS {
            let level = (step * 10 + 8) as u8;
            colors[GRAY_START + step] = Rgb {
                r: level,
                g: level,
                b: level,
            };
        }
        colors[NamedColor::Foreground as usize] = foreground;
        colors[NamedColor::Background as usize] = rgb(theme.background);
        colors[NamedColor::Cursor as usize] = theme.cursor.map_or(foreground, rgb);
        for index in 0..NORMAL_COLORS {
            colors[NamedColor::DimBlack as usize + index] = colors[index] * DIM_FACTOR;
        }
        colors[NamedColor::BrightForeground as usize] = foreground;
        colors[NamedColor::DimForeground as usize] = foreground * DIM_FACTOR;
        Ok(Self {
            colors,
            bold_is_bright: theme.bold_is_bright,
        })
    }

    /// The color at `index`, as the remote program overrode it with OSC 4/10/11/12 or as the theme sets it.
    pub(crate) fn color(&self, overrides: &Colors, index: usize) -> Rgb {
        overrides[index].unwrap_or(self.colors[index])
    }

    pub(crate) fn bold_is_bright(&self) -> bool {
        self.bold_is_bright
    }

    pub(crate) fn resolve(&self, overrides: &Colors, color: Color) -> Rgb {
        match color {
            Color::Named(named) => self.color(overrides, named as usize),
            Color::Indexed(index) => self.color(overrides, usize::from(index)),
            Color::Spec(rgb) => rgb,
        }
    }
}

pub(crate) fn dim(color: Rgb) -> Rgb {
    color * DIM_FACTOR
}

pub(crate) fn argb(color: Rgb) -> u32 {
    OPAQUE | u32::from(color.r) << 16 | u32::from(color.g) << 8 | u32::from(color.b)
}

fn rgb(argb: u32) -> Rgb {
    let [_, r, g, b] = argb.to_be_bytes();
    Rgb { r, g, b }
}
