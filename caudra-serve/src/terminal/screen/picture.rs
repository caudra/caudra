//! The rows a picture takes on the page, worked out as xterm's image addon
//! (0.9.0) sizes it, so the emulator moves the cursor past the picture as
//! the page does.

use std::ops::RangeInclusive;

use base64::Engine;
use base64::alphabet::STANDARD;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use serde::Deserialize;

/// The cell size the addon assumes before the renderer measured one.
const DEFAULT_CELL_WIDTH: f64 = 7.0;
const DEFAULT_CELL_HEIGHT: f64 = 14.0;
/// The addon's `pixelLimit`: the most pixels a picture may have.
const PIXEL_LIMIT: f64 = 4096.0 * 4096.0;
/// The addon's `iipSizeLimit`: the most bytes an inline image may have.
const INLINE_IMAGE_LIMIT: u64 = 20_000_000;
const INLINE_IMAGE_START: &[u8] = b"\x1b]1337;File=";
const SIXEL_START: &[u8] = b"\x1bP";
const SIXEL_ACTION: u8 = b'q';
const BELL: u8 = 0x07;
const STRING_END: &[u8] = b"\x1b\\";
const HEADER_END: u8 = b':';
const FIELD_SEPARATOR: u8 = b';';
const VALUE_SEPARATOR: u8 = b'=';
const AUTO: &[u8] = b"auto";
const PERCENT: &[u8] = b"%";
const PIXELS: &[u8] = b"px";
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);
/// What `IIPMetrics` reads at least of a picture to know its size.
const HEADER_BYTES: usize = 24;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const PNG_HEADER_CHUNK: &[u8] = b"IHDR";
const JPEG_START: &[u8] = b"\xff\xd8\xff";
const JPEG_FIRST_BLOCK: usize = 4;
const JPEG_MARKER: u8 = 0xff;
/// Baseline and progressive start of frame, which hold the size.
const JPEG_FRAME_STARTS: [u8; 2] = [0xc0, 0xc2];
const GIF_SIGNATURE: &[u8] = b"GIF8";
const GIF_VERSIONS: [u8; 2] = *b"79";
const GIF_VERSION_END: u8 = b'a';
/// The sixel decoder's states and controls.
const RASTER: u8 = b'"';
const REPEAT: u8 = b'!';
const COLOUR: u8 = b'#';
const CARRIAGE_RETURN: u8 = b'$';
const NEXT_BAND: u8 = b'-';
const PARAM_SEPARATOR: u8 = b';';
const SIXELS: RangeInclusive<u8> = 0x3f..=0x7e;
const SIXEL_OFFSET: u8 = 0x3f;
const BAND_ROWS: usize = 6;
/// Raster attributes size the picture only with all four parameters.
const RASTER_PARAMS: usize = 4;
const MAX_PARAMS: usize = 8;
const SEVEN_BITS: u8 = 0x7f;

/// The page's cell and screen in CSS pixels, as its renderer measured
/// them, zero where it had not.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Pixels {
    pub cell_width: f64,
    pub cell_height: f64,
    pub pixel_width: f64,
    pub pixel_height: f64,
}

impl Pixels {
    pub(crate) fn valid(&self) -> bool {
        [
            self.cell_width,
            self.cell_height,
            self.pixel_width,
            self.pixel_height,
        ]
        .iter()
        .all(|value| value.is_finite() && *value >= 0.0)
    }

    /// The cell, or the addon's default where the renderer had none.
    fn cell(&self) -> (f64, f64) {
        (
            or(self.cell_width, DEFAULT_CELL_WIDTH),
            or(self.cell_height, DEFAULT_CELL_HEIGHT),
        )
    }

    /// The screen, or as many default cells as it has where the renderer
    /// had none.
    fn screen(&self, columns: usize, rows: usize) -> (f64, f64) {
        let (cell_width, cell_height) = self.cell();
        (
            or(self.pixel_width, cell_width * columns as f64),
            or(self.pixel_height, cell_height * rows as f64),
        )
    }
}

/// JavaScript's `value || fallback` for a size.
fn or(value: f64, fallback: f64) -> f64 {
    if value > 0.0 { value } else { fallback }
}

/// The rows the picture in `bytes`, an inline image or sixel as the side
/// parser passes them, takes on a page of `columns` and `rows` cells, or
/// `None` when the page draws none and leaves the cursor.
pub(super) fn rows(bytes: &[u8], pixels: &Pixels, columns: usize, rows: usize) -> Option<usize> {
    let height = if let Some(image) = bytes.strip_prefix(INLINE_IMAGE_START) {
        inline_image_height(image, pixels, columns, rows)?
    } else {
        sixel_height(bytes.strip_prefix(SIXEL_START)?)?
    };
    let (_, cell_height) = pixels.cell();
    Some((height / cell_height).ceil() as usize).filter(|&rows| rows > 0)
}

/// The fields of an inline image's header the addon reads.
struct Header<'a> {
    inline: u64,
    size: u64,
    width: &'a [u8],
    height: &'a [u8],
    preserve_aspect_ratio: u64,
}

impl Default for Header<'_> {
    fn default() -> Self {
        Self {
            inline: 0,
            size: 0,
            width: AUTO,
            height: AUTO,
            preserve_aspect_ratio: 1,
        }
    }
}

/// The addon's `toInt`: digits only, none being zero.
fn integer(value: &[u8]) -> Option<u64> {
    value.iter().try_fold(0u64, |number, &digit| {
        digit.is_ascii_digit().then(|| {
            number
                .saturating_mul(10)
                .saturating_add(u64::from(digit - b'0'))
        })
    })
}

/// The addon's `toSize`: `auto`, or digits then `px`, `%` or nothing.
fn size(value: &[u8]) -> Option<&[u8]> {
    let digits = value
        .strip_suffix(PIXELS)
        .or_else(|| value.strip_suffix(PERCENT))
        .unwrap_or(value);
    (value == AUTO || (!digits.is_empty() && digits.iter().all(u8::is_ascii_digit)))
        .then_some(value)
}

fn header(fields: &[u8]) -> Option<Header<'_>> {
    let mut header = Header::default();
    for field in fields.split(|&byte| byte == FIELD_SEPARATOR) {
        let (key, value) = match field.iter().position(|&byte| byte == VALUE_SEPARATOR) {
            Some(at) => (&field[..at], &field[at + 1..]),
            None => (field, &[][..]),
        };
        match key {
            b"inline" => header.inline = integer(value)?,
            b"size" => header.size = integer(value)?,
            b"width" => header.width = size(value)?,
            b"height" => header.height = size(value)?,
            b"preserveAspectRatio" => header.preserve_aspect_ratio = integer(value)?,
            _ => {}
        }
    }
    Some(header)
}

/// The height in pixels the addon draws an inline image at.
fn inline_image_height(image: &[u8], pixels: &Pixels, columns: usize, rows: usize) -> Option<f64> {
    let image = image
        .strip_suffix(&[BELL])
        .or_else(|| image.strip_suffix(STRING_END))?;
    let end = image.iter().position(|&byte| byte == HEADER_END)?;
    let header = header(&image[..end])?;
    if header.inline == 0 || header.size == 0 || header.size > INLINE_IMAGE_LIMIT {
        return None;
    }
    let data = BASE64.decode(&image[end + 1..]).ok()?;
    let (width, height) = image_size(&data)?;
    let (width, height) = (f64::from(width), f64::from(height));
    if width * height >= PIXEL_LIMIT {
        return None;
    }
    let (width, height) = fitted(&header, width, height, pixels, columns, rows);
    let (width, height) = (width.floor(), height.floor());
    (width > 0.0 && height > 0.0 && width * height < PIXEL_LIMIT).then_some(height)
}

/// The addon's `_resize`: the size the header asks for, in cells, pixels
/// or a share of the screen, or the picture's own size shrunk to fit the
/// screen less a row.
fn fitted(
    header: &Header,
    width: f64,
    height: f64,
    pixels: &Pixels,
    columns: usize,
    rows: usize,
) -> (f64, f64) {
    let (cell_width, cell_height) = pixels.cell();
    let (screen_width, screen_height) = pixels.screen(columns, rows);
    let asked_width = dimension(header.width, screen_width, cell_width);
    let asked_height = dimension(header.height, screen_height, cell_height);
    match (asked_width > 0.0, asked_height > 0.0) {
        (false, false) => {
            let scale = (screen_width / width).min((screen_height - cell_height) / height);
            if scale < 1.0 {
                (width * scale, height * scale)
            } else {
                (width, height)
            }
        }
        (false, true) => (width * asked_height / height, asked_height),
        (true, asked) => {
            if header.preserve_aspect_ratio != 0 || !asked {
                (asked_width, height * asked_width / width)
            } else {
                (asked_width, asked_height)
            }
        }
    }
}

/// The addon's `_dim`: zero for `auto`.
fn dimension(value: &[u8], screen: f64, cell: f64) -> f64 {
    let number = |digits: &[u8]| integer(digits).map_or(0.0, |number| number as f64);
    if value == AUTO {
        0.0
    } else if let Some(share) = value.strip_suffix(PERCENT) {
        number(share) * screen / 100.0
    } else if let Some(pixels) = value.strip_suffix(PIXELS) {
        number(pixels)
    } else {
        number(value) * cell
    }
}

/// The byte at `index`, or zero past the end, as JavaScript reads it.
fn byte(data: &[u8], index: usize) -> u32 {
    data.get(index).copied().map_or(0, u32::from)
}

/// The width and height `IIPMetrics` reads from a PNG, JPEG or GIF header.
fn image_size(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < HEADER_BYTES {
        return None;
    }
    let big_endian =
        |at: usize| u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
    let size = if data.starts_with(PNG_SIGNATURE) && &data[12..16] == PNG_HEADER_CHUNK {
        (big_endian(16), big_endian(20))
    } else if data.starts_with(JPEG_START) {
        jpeg_size(data)
    } else if data.starts_with(GIF_SIGNATURE)
        && GIF_VERSIONS.contains(&data[4])
        && data[5] == GIF_VERSION_END
    {
        (
            u32::from(u16::from_le_bytes([data[6], data[7]])),
            u32::from(u16::from_le_bytes([data[8], data[9]])),
        )
    } else {
        return None;
    };
    Some(size).filter(|&(width, height)| width > 0 && height > 0)
}

/// `IIPMetrics`' `jpgSize`: the size in the first start of frame, found by
/// walking the blocks.
fn jpeg_size(data: &[u8]) -> (u32, u32) {
    let pair = |at: usize| byte(data, at) << 8 | byte(data, at + 1);
    let mut at = JPEG_FIRST_BLOCK;
    let mut block = pair(at) as usize;
    loop {
        at += block;
        if at >= data.len() || data[at] != JPEG_MARKER {
            return (0, 0);
        }
        if JPEG_FRAME_STARTS.contains(&(byte(data, at + 1) as u8)) {
            return if at + 8 < data.len() {
                (pair(at + 7), pair(at + 5))
            } else {
                (0, 0)
            };
        }
        at += 2;
        block = pair(at) as usize;
    }
}

/// The sixel decoder's state between controls.
#[derive(Clone, Copy, PartialEq)]
enum State {
    Data,
    Repeat,
    Colour,
}

/// The height in pixels the addon's sixel decoder gives the picture in
/// `sequence`, the bytes after the device control string's start, when it
/// is not zero: the raster attributes' when they come first with all four
/// parameters, else six rows a band and the rows of the last band drawn.
fn sixel_height(sequence: &[u8]) -> Option<f64> {
    let action = sequence.iter().position(|&byte| byte == SIXEL_ACTION)?;
    let data = sequence[action + 1..].strip_suffix(STRING_END)?;
    let (width, height) = raster(data).unwrap_or_else(|| bands(data));
    (height > 0 && (width * height) as f64 <= PIXEL_LIMIT).then_some(height as f64)
}

fn is_data(byte: u8) -> bool {
    SIXELS.contains(&byte) || [REPEAT, COLOUR, CARRIAGE_RETURN, NEXT_BAND].contains(&byte)
}

/// The width and height raster attributes give, when they come before any
/// sixel data with exactly four parameters.
fn raster(data: &[u8]) -> Option<(usize, usize)> {
    let mut bytes = data.iter().map(|&byte| byte & SEVEN_BITS);
    loop {
        let byte = bytes.next()?;
        if byte == RASTER {
            break;
        }
        if is_data(byte) {
            return None;
        }
    }
    let mut params = vec![0usize];
    for byte in bytes {
        if byte.is_ascii_digit() {
            let last = params.last_mut()?;
            *last = last
                .saturating_mul(10)
                .saturating_add(usize::from(byte - b'0'));
        } else if byte == PARAM_SEPARATOR {
            if params.len() < MAX_PARAMS {
                params.push(0);
            }
        } else if params.len() == RASTER_PARAMS {
            return Some((params[2], params[3]));
        } else if is_data(byte) {
            return None;
        }
    }
    None
}

/// The width and height of sixel data without raster attributes: the
/// widest band, and six rows a band ended plus the rows of the band
/// drawn last.
fn bands(data: &[u8]) -> (usize, usize) {
    let mut state = State::Data;
    let mut repeat = 0usize;
    let mut first_param = true;
    let mut column = 0usize;
    let mut band_width = 0usize;
    let mut band_bits = 0u8;
    let mut widest = 0usize;
    let mut ended = 0usize;
    for byte in data.iter().map(|&byte| byte & SEVEN_BITS) {
        if byte.is_ascii_digit() {
            if first_param {
                repeat = repeat
                    .saturating_mul(10)
                    .saturating_add(usize::from(byte - b'0'));
            }
        } else if SIXELS.contains(&byte) {
            column += if state == State::Repeat {
                repeat.max(1)
            } else {
                1
            };
            band_bits |= byte - SIXEL_OFFSET;
            state = State::Data;
        } else if byte == REPEAT || byte == COLOUR {
            (repeat, first_param) = (0, true);
            state = if byte == REPEAT {
                State::Repeat
            } else {
                State::Colour
            };
        } else if byte == CARRIAGE_RETURN {
            band_width = band_width.max(column);
            column = 0;
        } else if byte == NEXT_BAND {
            widest = widest.max(band_width.max(column));
            ended += 1;
            (column, band_width, band_bits) = (0, 0, 0);
        } else if byte == PARAM_SEPARATOR {
            first_param = false;
        }
    }
    let last_width = band_width.max(column);
    let last_rows = if last_width > 0 {
        (u8::BITS - band_bits.leading_zeros()) as usize
    } else {
        0
    };
    (widest.max(last_width), ended * BAND_ROWS + last_rows)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const COLUMNS: usize = 80;
    const ROWS: usize = 24;
    const CELL: Pixels = Pixels {
        cell_width: 9.0,
        cell_height: 17.5,
        pixel_width: 720.0,
        pixel_height: 420.0,
    };

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut data = PNG_SIGNATURE.to_vec();
        data.extend_from_slice(&13u32.to_be_bytes());
        data.extend_from_slice(PNG_HEADER_CHUNK);
        data.extend_from_slice(&width.to_be_bytes());
        data.extend_from_slice(&height.to_be_bytes());
        data.extend_from_slice(&[8, 2, 0, 0, 0]);
        data
    }

    fn gif(width: u16, height: u16) -> Vec<u8> {
        let mut data = b"GIF89a".to_vec();
        data.extend_from_slice(&width.to_le_bytes());
        data.extend_from_slice(&height.to_le_bytes());
        data.resize(HEADER_BYTES, 0);
        data
    }

    /// A JPEG with an application block before its start of frame.
    fn jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut data = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00];
        data.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08]);
        data.extend_from_slice(&height.to_be_bytes());
        data.extend_from_slice(&width.to_be_bytes());
        data.resize(HEADER_BYTES + 8, 0);
        data
    }

    fn inline_image(data: &[u8], options: &str) -> Vec<u8> {
        let mut bytes = INLINE_IMAGE_START.to_vec();
        bytes.extend_from_slice(format!("inline=1;size={};{options}:", data.len()).as_bytes());
        bytes.extend_from_slice(BASE64.encode(data).as_bytes());
        bytes.push(BELL);
        bytes
    }

    #[test_case(png(16, 16), "width=8;height=4;preserveAspectRatio=0", Some(4) ; "rows_asked_in_cells")]
    #[test_case(png(16, 16), "height=35px", Some(2) ; "height_in_pixels")]
    #[test_case(png(16, 16), "height=36px", Some(3) ; "height_in_pixels_past_a_row")]
    #[test_case(png(16, 16), "height=50%", Some(12) ; "height_as_a_share_of_the_screen")]
    #[test_case(png(16, 16), "width=18px", Some(2) ; "height_from_the_width_and_aspect")]
    #[test_case(png(16, 16), "width=18px;height=4", Some(2) ; "width_wins_while_keeping_the_aspect")]
    #[test_case(png(10, 1000), "", Some(23) ; "auto_shrinks_to_the_screen_less_a_row")]
    #[test_case(png(10, 35), "", Some(2) ; "auto_keeps_a_small_picture")]
    #[test_case(gif(10, 36), "", Some(3) ; "gif")]
    #[test_case(jpeg(10, 70), "", Some(4) ; "jpeg")]
    #[test_case(b"not a picture at all, too".to_vec(), "", None ; "unsupported_data")]
    #[test_case(png(16, 16), "height=4x", None ; "bad_size")]
    #[test_case(png(5000, 5000), "", None ; "past_the_pixel_limit")]
    fn inline_images_take_the_rows_the_addon_gives_them(
        data: Vec<u8>,
        options: &str,
        rows: Option<usize>,
    ) {
        assert_eq!(
            super::rows(&inline_image(&data, options), &CELL, COLUMNS, ROWS),
            rows
        );
    }

    #[test]
    fn an_inline_image_not_shown_inline_or_without_a_size_takes_no_rows() {
        let data = BASE64.encode(png(16, 16));
        for header in ["inline=0;size=10", "inline=1"] {
            let bytes = format!("\x1b]1337;File={header}:{data}\x07");
            assert_eq!(
                rows(bytes.as_bytes(), &CELL, COLUMNS, ROWS),
                None,
                "{header}"
            );
        }
    }

    #[test]
    fn without_measured_cells_the_addon_defaults_size_the_picture() {
        let image = inline_image(&png(16, 16), "height=29px");

        assert_eq!(rows(&image, &Pixels::default(), COLUMNS, ROWS), Some(3));
    }

    #[test_case(b"\x1bPq\"1;1;20;40#0!20~\x1b\\", Some(3) ; "raster_height")]
    #[test_case(b"\x1bP0;1;0q\"1;1;20;35#0!20~\x1b\\", Some(2) ; "raster_height_with_parameters")]
    #[test_case(b"\x1bPq\"1;1;0;40-\x1b\\", Some(3) ; "raster_height_alone_still_moves_the_cursor")]
    #[test_case(b"\x1bPq\"1;1;20;40\x1b\\", None ; "raster_attributes_without_data")]
    #[test_case(b"\x1bPq\"1;1;20;0#0~\x1b\\", None ; "raster_height_of_zero")]
    #[test_case(b"\x1bPq\"1;1;20#0~~-~~-~~\x1b\\", Some(2) ; "raster_without_a_height_counts_bands")]
    #[test_case(b"\x1bPq#0;2;0;0;100#0!40~-#0!40~\x1b\\", Some(1) ; "two_full_bands")]
    #[test_case(b"\x1bPq~-~-~-\x1b\\", Some(2) ; "three_ended_bands")]
    #[test_case(b"\x1bPq~-~-~-@\x1b\\", Some(2) ; "a_last_band_of_one_row")]
    #[test_case(b"\x1bPq~-~-~-~-~-?\x1b\\", Some(2) ; "a_last_band_of_blank_sixels")]
    #[test_case(b"\x1bPq\x1b\\", None ; "no_data")]
    fn sixels_take_the_rows_the_decoder_gives_them(sixel: &[u8], rows: Option<usize>) {
        assert_eq!(super::rows(sixel, &CELL, COLUMNS, ROWS), rows);
    }
}
