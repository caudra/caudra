//! The requested size, as exact pixels, a resolution tier, an aspect ratio,
//! or nothing. Backends take different ones, so each asks for the form it
//! speaks and gets it derived from whatever was given.

use std::fmt;

const AUTO: &str = "auto";
const PIXELS_SEPARATOR: char = 'x';
const ASPECT_SEPARATOR: char = ':';
const BOTH_MESSAGE: &str =
    "give the size as WIDTHxHEIGHT or as aspect_ratio with an optional 1K, 2K or 4K, not both";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeTier {
    OneK,
    TwoK,
    FourK,
}

impl SizeTier {
    const ALL: [Self; 3] = [Self::OneK, Self::TwoK, Self::FourK];

    pub const fn label(self) -> &'static str {
        match self {
            Self::OneK => "1K",
            Self::TwoK => "2K",
            Self::FourK => "4K",
        }
    }

    /// The long edge a tier stands for in pixels.
    pub const fn long_edge(self) -> u32 {
        match self {
            Self::OneK => 1024,
            Self::TwoK => 2048,
            Self::FourK => 3840,
        }
    }

    fn of_long_edge(edge: u32) -> Self {
        Self::ALL
            .into_iter()
            .find(|tier| edge <= tier.long_edge())
            .unwrap_or(Self::FourK)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImageSize {
    pixels: Option<(u32, u32)>,
    tier: Option<SizeTier>,
    aspect: Option<(u32, u32)>,
}

impl ImageSize {
    /// `size` is `auto`, `WIDTHxHEIGHT` or a tier; `aspect_ratio` is `W:H`.
    pub fn parse(size: Option<&str>, aspect_ratio: Option<&str>) -> Result<Self, String> {
        let mut parsed = Self::default();
        match size
            .map(str::trim)
            .filter(|size| !size.eq_ignore_ascii_case(AUTO))
        {
            None => {}
            Some(size) => {
                if let Some(tier) = SizeTier::ALL
                    .into_iter()
                    .find(|tier| tier.label().eq_ignore_ascii_case(size))
                {
                    parsed.tier = Some(tier);
                } else {
                    parsed.pixels = Some(pair(size, PIXELS_SEPARATOR).ok_or_else(|| {
                        format!("size `{size}` must be auto, 1K, 2K, 4K or WIDTHxHEIGHT")
                    })?);
                }
            }
        }
        if let Some(aspect) = aspect_ratio.map(str::trim) {
            if parsed.pixels.is_some() {
                return Err(BOTH_MESSAGE.into());
            }
            parsed.aspect = Some(
                pair(aspect, ASPECT_SEPARATOR)
                    .ok_or_else(|| format!("aspect_ratio `{aspect}` must look like 16:9"))?,
            );
        }
        Ok(parsed)
    }

    pub fn pixels(width: u32, height: u32) -> Self {
        Self {
            pixels: Some((width, height)),
            ..Self::default()
        }
    }

    /// The pixels asked for exactly, if they were.
    pub fn exact(&self) -> Option<(u32, u32)> {
        self.pixels
    }

    pub fn is_auto(&self) -> bool {
        *self == Self::default()
    }

    /// The explicit ratio, else the one exact pixels reduce to.
    pub fn aspect(&self) -> Option<(u32, u32)> {
        self.aspect.or_else(|| {
            self.pixels.map(|(width, height)| {
                let divisor = gcd(width, height);
                (width / divisor, height / divisor)
            })
        })
    }

    /// Exact pixels when given, else derived from the tier and ratio,
    /// rounded to `multiple`. `None` when nothing was asked.
    pub fn dimensions(&self, multiple: u32) -> Option<(u32, u32)> {
        if self.is_auto() {
            return None;
        }
        if let Some(pixels) = self.pixels {
            return Some(pixels);
        }
        let long = self.tier.unwrap_or(SizeTier::OneK).long_edge();
        let (ratio_width, ratio_height) = self.aspect.unwrap_or((1, 1));
        let short = |numerator: u32, denominator: u32| {
            round_to(
                u64::from(long) * u64::from(numerator) / u64::from(denominator),
                multiple,
            )
        };
        Some(if ratio_width >= ratio_height {
            (long, short(ratio_height, ratio_width))
        } else {
            (short(ratio_width, ratio_height), long)
        })
    }

    /// The explicit tier, else the one exact pixels fall in.
    pub fn tier(&self) -> Option<SizeTier> {
        self.tier.or_else(|| {
            self.pixels
                .map(|(width, height)| SizeTier::of_long_edge(width.max(height)))
        })
    }
}

impl fmt::Display for ImageSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.pixels, self.tier, self.aspect) {
            (Some((width, height)), _, _) => write!(f, "{width}x{height}"),
            (None, None, None) => f.write_str(AUTO),
            (None, tier, aspect) => {
                let parts: Vec<String> = aspect
                    .map(|(width, height)| format!("{width}:{height}"))
                    .into_iter()
                    .chain(tier.map(|tier| tier.label().to_owned()))
                    .collect();
                f.write_str(&parts.join(" "))
            }
        }
    }
}

fn pair(text: &str, separator: char) -> Option<(u32, u32)> {
    let (left, right) = text.split_once(separator)?;
    let left: u32 = left.trim().parse().ok()?;
    let right: u32 = right.trim().parse().ok()?;
    (left > 0 && right > 0).then_some((left, right))
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.max(1)
}

fn round_to(value: u64, multiple: u32) -> u32 {
    let multiple = u64::from(multiple.max(1));
    let rounded = ((value + multiple / 2) / multiple * multiple).max(multiple);
    u32::try_from(rounded).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{BOTH_MESSAGE, ImageSize, SizeTier};

    const MULTIPLE: u32 = 16;

    #[test_case(None, None, None; "nothing_is_auto")]
    #[test_case(Some("auto"), None, None; "auto")]
    #[test_case(Some("1536x1024"), None, Some((1536, 1024)); "exact")]
    #[test_case(Some("2K"), None, Some((2048, 2048)); "tier_square")]
    #[test_case(None, Some("16:9"), Some((1024, 576)); "ratio_at_1k")]
    #[test_case(Some("4k"), Some("9:16"), Some((2160, 3840)); "portrait_4k")]
    #[test_case(Some("1K"), Some("3:2"), Some((1024, 688)); "rounded_to_multiple")]
    fn dimensions_follow_from_any_form(
        size: Option<&str>,
        aspect: Option<&str>,
        expected: Option<(u32, u32)>,
    ) {
        let parsed = ImageSize::parse(size, aspect).unwrap();
        assert_eq!(parsed.dimensions(MULTIPLE), expected);
        assert_eq!(parsed.is_auto(), expected.is_none());
    }

    #[test_case(Some("1536x1024"), None, Some((3, 2)), Some(SizeTier::TwoK); "pixels_reduce")]
    #[test_case(Some("1K"), Some("21:9"), Some((21, 9)), Some(SizeTier::OneK); "explicit")]
    #[test_case(Some("4000x2000"), None, Some((2, 1)), Some(SizeTier::FourK); "beyond_4k")]
    fn aspect_and_tier_follow_from_pixels(
        size: Option<&str>,
        aspect: Option<&str>,
        ratio: Option<(u32, u32)>,
        tier: Option<SizeTier>,
    ) {
        let parsed = ImageSize::parse(size, aspect).unwrap();
        assert_eq!(parsed.aspect(), ratio);
        assert_eq!(parsed.tier(), tier);
    }

    #[test_case(Some("big"), None; "unknown_size")]
    #[test_case(Some("0x512"), None; "zero_edge")]
    #[test_case(None, Some("wide"); "unknown_ratio")]
    fn malformed_sizes_are_refused(size: Option<&str>, aspect: Option<&str>) {
        assert!(ImageSize::parse(size, aspect).is_err());
    }

    #[test]
    fn exact_pixels_and_a_ratio_conflict() {
        assert_eq!(
            ImageSize::parse(Some("1024x1024"), Some("16:9")).unwrap_err(),
            BOTH_MESSAGE
        );
    }

    #[test_case(None, None, "auto"; "auto")]
    #[test_case(Some("1024x1536"), None, "1024x1536"; "pixels")]
    #[test_case(Some("2K"), Some("16:9"), "16:9 2K"; "ratio_and_tier")]
    fn displays_as_requested(size: Option<&str>, aspect: Option<&str>, expected: &str) {
        assert_eq!(
            ImageSize::parse(size, aspect).unwrap().to_string(),
            expected
        );
    }
}
