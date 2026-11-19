//! QR codes of sign-in links: SVG path data for the web UI to draw, and
//! text for the terminal to print.

use std::fmt::Write;

use qrcode::render::unicode::Dense1x2;
use qrcode::types::QrError;
use qrcode::{Color, EcLevel, QrCode};
use serde::{Deserialize, Serialize};

/// The smallest code, which a phone camera reads best on a screen.
const ERROR_CORRECTION: EcLevel = EcLevel::L;
/// Dark modules on a light background whatever the terminal's theme, since
/// some scanners read no inverted code.
const BLACK_ON_WHITE: &str = "\x1b[30;107m";
const RESET: &str = "\x1b[0m";

/// A code as the web UI draws it, in modules, without the quiet zone.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct QrView {
    pub size: usize,
    /// SVG path data: a one-module-high rectangle for each run of dark
    /// modules in a row.
    pub path: String,
}

pub(crate) fn view(text: &str) -> Result<QrView, QrError> {
    let code = encode(text)?;
    let size = code.width();
    let colors = code.to_colors();
    let mut path = String::new();
    for (y, row) in colors.chunks_exact(size).enumerate() {
        let mut x = 0;
        while x < size {
            let run = row[x..]
                .iter()
                .take_while(|color| **color == Color::Dark)
                .count();
            if run > 0 {
                let _ = write!(path, "M{x} {y}h{run}v1h-{run}z");
            }
            x += run.max(1);
        }
    }
    Ok(QrView { size, path })
}

/// `text` as a code the terminal shows two rows to a line, or `None` when
/// it does not fit in one.
pub(crate) fn terminal(text: &str) -> Option<String> {
    let image = pairing_qr(text)?;
    Some(
        image
            .lines()
            .map(|line| format!("{BLACK_ON_WHITE}{line}{RESET}"))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

pub fn pairing_qr(text: &str) -> Option<String> {
    Some(encode(text).ok()?.render::<Dense1x2>().build())
}

fn encode(text: &str) -> Result<QrCode, QrError> {
    QrCode::with_error_correction_level(text, ERROR_CORRECTION)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const SHORT: &str = "http://192.168.1.20:22837/";
    const LINK: &str = "http://100.64.0.2:22837/#code=Vb2xTq0pZ4mKc8sNw1yR6fHj3LuEa9gD5oIiBvXtYz7";
    /// Four light modules on each side.
    const QUIET_ZONE: usize = 8;
    const TOO_LONG: usize = 8000;

    /// The modules `path` draws, read back from its rectangles.
    fn drawn(view: &QrView) -> Vec<Color> {
        let mut modules = vec![Color::Light; view.size * view.size];
        for rectangle in view.path.split_terminator('z') {
            let (start, rest) = rectangle.trim_start_matches('M').split_once('h').unwrap();
            let (x, y) = start.split_once(' ').unwrap();
            let (x, y): (usize, usize) = (x.parse().unwrap(), y.parse().unwrap());
            let (run, back) = rest.split_once("v1h-").unwrap();
            assert_eq!(run, back);
            let run: usize = run.parse().unwrap();
            modules[y * view.size + x..y * view.size + x + run].fill(Color::Dark);
        }
        modules
    }

    #[test_case(SHORT ; "short")]
    #[test_case(LINK ; "sign_in_link")]
    fn view_path_draws_every_dark_module_and_no_other(text: &str) {
        let view = view(text).unwrap();

        let code = encode(text).unwrap();
        assert_eq!(view.size, code.width());
        assert_eq!(drawn(&view), code.to_colors());
    }

    #[test_case(SHORT ; "short")]
    #[test_case(LINK ; "sign_in_link")]
    fn terminal_lines_are_one_width_and_black_on_white(text: &str) {
        let printed = terminal(text).unwrap();

        let lines: Vec<&str> = printed.lines().collect();
        let modules = encode(text).unwrap().width();
        assert_eq!(lines.len(), (modules + QUIET_ZONE).div_ceil(2));
        for line in lines {
            let shown = line
                .strip_prefix(BLACK_ON_WHITE)
                .and_then(|line| line.strip_suffix(RESET))
                .unwrap();
            assert_eq!(shown.chars().count(), modules + QUIET_ZONE);
        }
    }

    #[test]
    fn terminal_is_none_for_text_no_code_holds() {
        assert_eq!(terminal(&"a".repeat(TOO_LONG)), None);
    }
}
