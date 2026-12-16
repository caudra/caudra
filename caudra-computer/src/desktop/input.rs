//! What the agent's pointer calls send the desktop, as RFB pointer events.

/// One RFB input event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// The pointer at (`x`, `y`) with `buttons` held, one bit each.
    Pointer {
        x: u16,
        y: u16,
        buttons: u8,
    },
    Key {
        keysym: u32,
        down: bool,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Button {
    #[default]
    Left,
    Middle,
    Right,
}

impl Button {
    const fn mask(self) -> u8 {
        match self {
            Self::Left => 1,
            Self::Middle => 1 << 1,
            Self::Right => 1 << 2,
        }
    }
}

const WHEEL_UP: u8 = 1 << 3;
const WHEEL_DOWN: u8 = 1 << 4;
const WHEEL_LEFT: u8 = 1 << 5;
const WHEEL_RIGHT: u8 = 1 << 6;
/// The most wheel notches one scroll turns on each axis.
pub const MAX_SCROLL_NOTCHES: u32 = 50;
/// The pointer moves through this many points between a drag's ends, so the guest sees a drag.
const DRAG_STEPS: i32 = 8;

pub type Point = (u16, u16);

/// DOM's `MouseEvent.buttons` bits, which number the secondary and the auxiliary button the other
/// way round from X.
const DOM_PRIMARY: u8 = 1;
const DOM_SECONDARY: u8 = 1 << 1;
const DOM_AUXILIARY: u8 = 1 << 2;

/// The X buttons held for a viewer's DOM `buttons`.
pub fn dom_buttons(buttons: u8) -> u8 {
    let held = |bit: u8, button: Button| match buttons & bit {
        0 => 0,
        _ => button.mask(),
    };
    held(DOM_PRIMARY, Button::Left)
        | held(DOM_SECONDARY, Button::Right)
        | held(DOM_AUXILIARY, Button::Middle)
}

fn at((x, y): Point, buttons: u8) -> Input {
    Input::Pointer { x, y, buttons }
}

/// `count` presses of `button` at `point`.
pub fn click(point: Point, button: Button, count: u8) -> Vec<Input> {
    let mut inputs = vec![at(point, 0)];
    for _ in 0..count {
        inputs.push(at(point, button.mask()));
        inputs.push(at(point, 0));
    }
    inputs
}

pub fn moved(point: Point) -> Vec<Input> {
    vec![at(point, 0)]
}

/// `button` pressed at `from`, carried to `to` and let go there.
pub fn drag(from: Point, to: Point, button: Button) -> Vec<Input> {
    let held = button.mask();
    let step = |start: u16, end: u16, index: i32| {
        let travelled = (i32::from(end) - i32::from(start)) * index / DRAG_STEPS;
        u16::try_from(i32::from(start) + travelled).unwrap_or(end)
    };
    let mut inputs = vec![at(from, 0), at(from, held)];
    inputs.extend(
        (1..=DRAG_STEPS)
            .map(|index| at((step(from.0, to.0, index), step(from.1, to.1, index)), held)),
    );
    inputs.push(at(to, 0));
    inputs
}

/// The wheel turned `dx` notches right and `dy` down at `point`, negative for left and up, each
/// at most [`MAX_SCROLL_NOTCHES`].
pub fn scroll(point: Point, dx: i32, dy: i32) -> Vec<Input> {
    let notches = |delta: i32, negative: u8, positive: u8| {
        let mask = match delta < 0 {
            true => negative,
            false => positive,
        };
        (0..delta.unsigned_abs().min(MAX_SCROLL_NOTCHES)).flat_map(move |_| [mask, 0])
    };
    let mut inputs = vec![at(point, 0)];
    inputs.extend(
        notches(dy, WHEEL_UP, WHEEL_DOWN)
            .chain(notches(dx, WHEEL_LEFT, WHEEL_RIGHT))
            .map(|buttons| at(point, buttons)),
    );
    inputs
}

/// What lets go of the keys and buttons `batch` may have left pressed: those still down at its
/// end once it `finished`, else every one it pressed, as it may have stopped anywhere.
pub fn releases(batch: &[Input], finished: bool) -> Vec<Input> {
    let mut keys: Vec<u32> = Vec::new();
    let mut pointer = None;
    let mut pressed = false;
    for input in batch {
        match *input {
            Input::Key { keysym, down } => {
                if down && !keys.contains(&keysym) {
                    keys.push(keysym);
                } else if !down && finished {
                    keys.retain(|held| *held != keysym);
                }
            }
            Input::Pointer { x, y, buttons } => {
                pointer = Some((x, y));
                pressed = buttons != 0 || (pressed && !finished);
            }
        }
    }
    let mut releases: Vec<Input> = keys
        .into_iter()
        .map(|keysym| Input::Key {
            keysym,
            down: false,
        })
        .collect();
    releases.extend(pointer.filter(|_| pressed).map(|point| at(point, 0)));
    releases
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        Button, Input, MAX_SCROLL_NOTCHES, Point, click, dom_buttons, drag, releases, scroll,
    };

    const POINT: Point = (10, 20);
    const ELSEWHERE: Point = (90, 4);
    const KEYSYM: u32 = 0x61;

    fn pointer((x, y): Point, buttons: u8) -> Input {
        Input::Pointer { x, y, buttons }
    }

    fn key(down: bool) -> Input {
        Input::Key {
            keysym: KEYSYM,
            down,
        }
    }

    #[test_case(vec![key(true), key(false)], true, Vec::new() ; "a_finished_key_press")]
    #[test_case(vec![key(true), key(false)], false, vec![key(false)] ; "a_key_press_cut_short")]
    #[test_case(vec![key(true)], true, vec![key(false)] ; "a_key_left_down")]
    #[test_case(drag(POINT, ELSEWHERE, Button::Left), true, Vec::new() ; "a_finished_drag")]
    #[test_case(drag(POINT, ELSEWHERE, Button::Left), false, vec![pointer(ELSEWHERE, 0)] ; "a_drag_cut_short")]
    fn a_batch_releases_what_it_may_have_left_pressed(
        batch: Vec<Input>,
        finished: bool,
        expected: Vec<Input>,
    ) {
        assert_eq!(releases(&batch, finished), expected);
    }

    fn held(inputs: &[Input]) -> Vec<u8> {
        inputs
            .iter()
            .map(|input| match input {
                Input::Pointer { buttons, .. } => *buttons,
                Input::Key { .. } => panic!("a pointer call sent a key: {input:?}"),
            })
            .collect()
    }

    #[test_case(Button::Left, 1, &[0, 1, 0] ; "a_left_click")]
    #[test_case(Button::Right, 1, &[0, 4, 0] ; "a_right_click")]
    #[test_case(Button::Left, 2, &[0, 1, 0, 1, 0] ; "a_double_click")]
    fn a_click_presses_and_lets_go_in_place(button: Button, count: u8, expected: &[u8]) {
        let inputs = click(POINT, button, count);

        assert!(
            inputs
                .iter()
                .all(|input| matches!(input, Input::Pointer { x: 10, y: 20, .. }))
        );
        assert_eq!(held(&inputs), expected);
    }

    #[test]
    fn a_drag_holds_the_button_from_one_end_to_the_other() {
        let inputs = drag(POINT, ELSEWHERE, Button::Left);

        assert_eq!(inputs[1], pointer(POINT, 1));
        assert_eq!(inputs[inputs.len() - 2], pointer(ELSEWHERE, 1));
        assert_eq!(inputs.last(), Some(&pointer(ELSEWHERE, 0)));
    }

    #[test_case(0, 2, &[0, 16, 0, 16, 0] ; "down")]
    #[test_case(0, -1, &[0, 8, 0] ; "up")]
    #[test_case(-1, 0, &[0, 32, 0] ; "left")]
    #[test_case(1, 0, &[0, 64, 0] ; "right")]
    fn a_scroll_turns_the_wheel_a_notch_at_a_time(dx: i32, dy: i32, expected: &[u8]) {
        assert_eq!(held(&scroll(POINT, dx, dy)), expected);
    }

    #[test]
    fn a_scroll_turns_at_most_the_bound() {
        let inputs = scroll(POINT, 0, i32::MIN);

        assert_eq!(inputs.len(), 1 + 2 * MAX_SCROLL_NOTCHES as usize);
    }

    #[test_case(1, 1 ; "primary_is_left")]
    #[test_case(2, 4 ; "secondary_is_right")]
    #[test_case(4, 2 ; "auxiliary_is_middle")]
    #[test_case(3, 5 ; "left_and_right_together")]
    fn viewer_buttons_map_to_x_buttons(dom: u8, expected: u8) {
        assert_eq!(dom_buttons(dom), expected);
    }
}
