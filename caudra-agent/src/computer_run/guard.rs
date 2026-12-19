//! What keeps a run from sending an input twice on one screen, kept in the run so it holds
//! across `step` calls, a resume, a hold and a cancelled call. A screen whose window lists
//! elements is told apart by its window and elements; any other, the panels' elements alone
//! included, by a coarse picture of it, its top strip left out, compared within a tolerance, so
//! a ticking clock or a blinking caret does not count as a change.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::ImageFormat;
use image::imageops::{self, FilterType};

use crate::tools::native::computer::wire::ObserveReply;

/// The cells a coarse picture of the screen splits it into, each about 16 px of a 1280 by 800
/// screenshot.
const COLUMNS: u32 = 80;
const ROWS: u32 = 50;
/// The top strip a coarse picture leaves out, in thousandths of the screen's height, where a
/// desktop's panel shows its clock.
const MASKED_TOP: u32 = 40;
const WHOLE: u32 = 1_000;
/// How far a cell's mean brightness may move, out of 255, and still look the same: a caret one
/// pixel wide across a cell moves it less.
const TOLERANCE: u8 = 12;
/// The cells each way around a target that show an input's effect.
const NEAR_CELLS: u32 = 2;

/// One look at the desktop, by what tells it from another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Look {
    /// The window and its elements, hashed.
    Listed(u64),
    /// A screen whose window lists no elements, as the mean brightness of each cell.
    Pictured(Vec<u8>),
}

impl Look {
    /// How `observation` looks. A screenshot the server left out as unchanged looks as `last`.
    pub(super) fn of(observation: &ObserveReply, last: Option<&Look>) -> Self {
        let mut hasher = DefaultHasher::new();
        if observation.elements.iter().any(|element| !element.shell) {
            observation.window.hash(&mut hasher);
            for element in &observation.elements {
                element.role.hash(&mut hasher);
                element.label.hash(&mut hasher);
                element.center.hash(&mut hasher);
                element.states.hash(&mut hasher);
                element.text.hash(&mut hasher);
            }
            return Self::Listed(hasher.finish());
        }
        match (&observation.screenshot.png, last) {
            (Some(png), _) => cells(png).map_or_else(
                || {
                    png.hash(&mut hasher);
                    Self::Listed(hasher.finish())
                },
                Self::Pictured,
            ),
            (None, Some(last)) => last.clone(),
            (None, None) => {
                observation.screenshot.unchanged_since.hash(&mut hasher);
                Self::Listed(hasher.finish())
            }
        }
    }

    /// Whether `other` shows the desktop as this look does, outside the top strip.
    pub(super) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Pictured(mine), Self::Pictured(theirs)) => {
                let shown = (ROWS * MASKED_TOP).div_ceil(WHOLE) * COLUMNS;
                within(&mine[shown as usize..], &theirs[shown as usize..])
            }
            _ => self == other,
        }
    }

    /// Whether `other` differs around `point` of a `width` by `height` screenshot, or anywhere
    /// when the point is unknown or the looks are not pictures.
    fn changed_near(&self, other: &Self, point: Option<(u32, u32)>, size: (u32, u32)) -> bool {
        let (Self::Pictured(mine), Self::Pictured(theirs), Some((x, y))) = (self, other, point)
        else {
            return !self.same(other);
        };
        let (width, height) = (size.0.max(1), size.1.max(1));
        let column = (x * COLUMNS / width).min(COLUMNS - 1);
        let row = (y * ROWS / height).min(ROWS - 1);
        let near =
            |at: u32, end: u32| at.saturating_sub(NEAR_CELLS)..(at + NEAR_CELLS + 1).min(end);
        near(row, ROWS).any(|row| {
            near(column, COLUMNS).any(|column| {
                let cell = (row * COLUMNS + column) as usize;
                mine[cell].abs_diff(theirs[cell]) > TOLERANCE
            })
        })
    }
}

/// An input of unknown effect: the look it went out on, and where on the screenshot it landed.
#[derive(Debug, Clone)]
pub(super) struct Uncertain {
    pub look: Look,
    pub point: Option<(u32, u32)>,
    pub size: (u32, u32),
}

impl Uncertain {
    /// Whether `look` shows the input took effect: a change around where it landed, or
    /// anywhere when that is unknown.
    pub(super) fn shown_by(&self, look: &Look) -> bool {
        self.look.changed_near(look, self.point, self.size)
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Guards {
    /// The newest look at the desktop.
    pub last: Option<Look>,
    /// Looks in a row that showed the desktop as the one before.
    pub unchanged: usize,
    /// Every input sent since the desktop last changed, by signature.
    pub sent: HashSet<String>,
    /// An input that may have gone out with no effect seen yet, which holds every other back.
    pub uncertain: Option<Uncertain>,
}

impl Guards {
    /// Takes `look` as the newest, answering whether it shows the desktop as the one before.
    /// A change forgets the inputs sent on the earlier screen.
    pub(super) fn notice(&mut self, look: Look) -> bool {
        let same = self.last.as_ref().is_some_and(|last| last.same(&look));
        self.last = Some(look);
        match same {
            true => self.unchanged += 1,
            false => {
                self.unchanged = 0;
                self.sent.clear();
            }
        }
        same
    }
}

fn within(mine: &[u8], theirs: &[u8]) -> bool {
    mine.len() == theirs.len()
        && mine
            .iter()
            .zip(theirs)
            .all(|(mine, theirs)| mine.abs_diff(*theirs) <= TOLERANCE)
}

/// The mean brightness of each cell of base64 PNG `png`, `None` when it does not decode.
fn cells(png: &str) -> Option<Vec<u8>> {
    let bytes = STANDARD.decode(png).ok()?;
    let screen = image::load_from_memory_with_format(&bytes, ImageFormat::Png)
        .ok()?
        .to_luma8();
    Some(imageops::resize(&screen, COLUMNS, ROWS, FilterType::Triangle).into_raw())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{GrayImage, Luma};
    use test_case::test_case;

    use super::{COLUMNS, Guards, Look, ROWS, STANDARD, Uncertain, cells};
    use crate::computer_run::tests::{element, observation};
    use crate::tools::native::computer::wire::{DesktopReply, ElementReply, WindowReply};
    use base64::Engine;
    use image::ImageFormat;

    const PANEL_ID: &str = "e1";
    const WINDOW_ID: &str = "w1";
    const PANEL_ROLE: &str = "toggle button";
    const PANEL_LABEL: &str = "Applications";
    const WIDTH: u32 = 1280;
    const HEIGHT: u32 = 800;
    const DARK: u8 = 30;
    const LIGHT: u8 = 230;
    /// The panel's clock, inside the top strip a look leaves out.
    const CLOCK: (u32, u32, u32, u32) = (1160, 4, 60, 18);
    /// A one-pixel caret in the editor.
    const CARET: (u32, u32, u32, u32) = (10, 95, 1, 16);
    /// The File menu, open under its title.
    const MENU: (u32, u32, u32, u32) = (5, 85, 280, 380);
    const FILE_MENU: (u32, u32) = (23, 70);
    const FAR_AWAY: (u32, u32) = (1000, 600);

    fn screen(painted: &[(u32, u32, u32, u32)]) -> String {
        let mut image = GrayImage::from_pixel(WIDTH, HEIGHT, Luma([DARK]));
        for (x, y, width, height) in painted {
            for py in *y..y + height {
                for px in *x..x + width {
                    image.put_pixel(px, py, Luma([LIGHT]));
                }
            }
        }
        let mut png = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        STANDARD.encode(png)
    }

    fn look(painted: &[(u32, u32, u32, u32)]) -> Look {
        looked(painted, Vec::new())
    }

    fn looked(painted: &[(u32, u32, u32, u32)], elements: Vec<ElementReply>) -> Look {
        let mut bare = observation(elements);
        bare.screenshot.png = Some(screen(painted));
        Look::of(&bare, None)
    }

    fn panel() -> ElementReply {
        let mut panel = element(PANEL_ID, PANEL_ROLE, PANEL_LABEL, &[]);
        panel.shell = true;
        panel
    }

    #[test_case(&[CLOCK] ; "a_ticking_clock_in_the_panel")]
    #[test_case(&[CARET] ; "a_blinking_caret")]
    fn a_screen_without_elements_looks_the_same_through(painted: &[(u32, u32, u32, u32)]) {
        assert!(look(&[]).same(&look(painted)));
    }

    #[test_case(Vec::new ; "a_screen_without_elements")]
    #[test_case(|| vec![panel()] ; "a_window_that_lists_only_the_panels")]
    fn an_open_menu_changes(elements: fn() -> Vec<ElementReply>) {
        assert!(!looked(&[], elements()).same(&looked(&[MENU], elements())));
    }

    #[test_case(FILE_MENU, true ; "around_the_target")]
    #[test_case(FAR_AWAY, false ; "far_from_the_target")]
    fn an_uncertain_input_shows_its_effect_only_where_it_landed(point: (u32, u32), shown: bool) {
        let uncertain = Uncertain {
            look: look(&[]),
            point: Some(point),
            size: (WIDTH, HEIGHT),
        };

        assert_eq!(uncertain.shown_by(&look(&[MENU])), shown);
    }

    #[test]
    fn a_screenshot_left_out_as_unchanged_looks_as_the_last() {
        let last = look(&[MENU]);
        let mut unchanged = observation(Vec::new());
        unchanged.screenshot.png = None;

        assert_eq!(Look::of(&unchanged, Some(&last)), last);
    }

    #[test]
    fn a_changed_screen_forgets_what_was_sent_on_the_one_before() {
        let mut guards = Guards::default();
        guards.notice(look(&[]));
        guards.sent.insert(String::from("click"));

        assert!(guards.notice(look(&[CARET])));
        assert_eq!(guards.unchanged, 1);
        assert!(!guards.notice(look(&[MENU])));
        assert!(guards.sent.is_empty() && guards.unchanged == 0);
    }

    #[test]
    fn the_windows_beside_the_screenshot_change_no_look() {
        let listed = observation(vec![element("e1", "menu", PANEL_LABEL, &[])]);
        let mut churned = listed.clone();
        churned.screenshot.desktop = Some(DesktopReply {
            windows: vec![WindowReply {
                id: WINDOW_ID.to_owned(),
                title: Some(PANEL_LABEL.to_owned()),
                ..WindowReply::default()
            }],
            ..DesktopReply::default()
        });

        assert_eq!(Look::of(&churned, None), Look::of(&listed, None));
    }

    #[test]
    fn a_coarse_picture_has_a_cell_for_each_column_and_row() {
        assert_eq!(
            cells(&screen(&[])).unwrap().len(),
            (COLUMNS * ROWS) as usize
        );
    }
}
