//! The page's own mouse cursor under a screencast viewer's pointer. A read runs in an isolated
//! world, so the page's scripts never see it, and keeps only a CSS keyword of what the page
//! answers, so no image of the page's reaches the UI.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::task::JoinHandle;

use crate::tabs::{Browser, ViewerSession};
use crate::viewer::finished;
use crate::wire::CURSOR_KEYWORDS;

const SCRIPT: &str = include_str!("../assets/cursor.js");
const WORLD: &str = "caudra-cursor";
/// How long a read may take, as a dialog the page opened holds its scripts up.
const READ_DEADLINE: Duration = Duration::from_secs(1);
const AUTO: &str = "auto";
const TEXT: &str = "text";
const DEFAULT: &str = "default";
const VENDOR_PREFIX: &str = "-webkit-";

/// Reads the cursor where the pointer went, one read at a time: a point that arrives during a
/// read replaces the one before it and is read once the read ends.
#[derive(Default)]
pub(crate) struct PageCursor {
    /// The keyword sent last, which a read finding it again leaves unsent.
    shown: Option<&'static str>,
    next: Option<(f64, f64)>,
    reading: Option<JoinHandle<Option<&'static str>>>,
}

impl PageCursor {
    pub(crate) fn moved(&mut self, session: &ViewerSession, x: f64, y: f64) {
        self.next = Some((x, y));
        self.read(session);
    }

    fn read(&mut self, session: &ViewerSession) {
        if self.reading.is_some() {
            return;
        }
        let Some((x, y)) = self.next.take() else {
            return;
        };
        let browser = Arc::clone(session.browser());
        let (id, frame) = (session.id().to_owned(), session.target().to_owned());
        self.reading = Some(tokio::spawn(async move {
            read(&browser, &id, &frame, x, y).await
        }));
    }

    /// The keyword the read under way found, `None` when it failed, and never while there is none.
    pub(crate) async fn read_done(&mut self) -> Option<&'static str> {
        finished(&mut self.reading).await.ok().flatten()
    }

    /// `found` when it differs from the keyword sent last. Starts reading the latest point.
    pub(crate) fn changed(
        &mut self,
        session: &ViewerSession,
        found: Option<&'static str>,
    ) -> Option<&'static str> {
        self.read(session);
        let cursor = found.filter(|cursor| self.shown != Some(cursor))?;
        self.shown = Some(cursor);
        Some(cursor)
    }

    /// Drops the read under way and the keyword sent last, so the next tab's first read is sent.
    pub(crate) fn reset(&mut self) {
        if let Some(reading) = self.reading.take() {
            reading.abort();
        }
        *self = Self::default();
    }
}

/// The keyword at `x`, `y` of the page in `frame`, which CDP session `session` reaches. The world
/// is looked up on each read, as Chromium keeps one per document and the document may have gone.
async fn read(
    browser: &Browser,
    session: &str,
    frame: &str,
    x: f64,
    y: f64,
) -> Option<&'static str> {
    let world = browser
        .cdp
        .call_within(
            "Page.createIsolatedWorld",
            json!({ "frameId": frame, "worldName": WORLD }),
            Some(session),
            READ_DEADLINE,
        )
        .await
        .ok()?;
    let reply = browser
        .cdp
        .call_within(
            "Runtime.callFunctionOn",
            json!({ "functionDeclaration": SCRIPT, "executionContextId": world["executionContextId"], "arguments": [{ "value": x }, { "value": y }], "returnByValue": true }),
            Some(session),
            READ_DEADLINE,
        )
        .await
        .ok()?;
    let found = &reply["result"]["value"];
    Some(keyword(
        found["cursor"].as_str()?,
        found["text"].as_bool().unwrap_or_default(),
    ))
}

/// The keyword a computed `cursor` value shows: the fallback keyword after any images, `auto` as
/// Chromium resolves it, `text` over text and `default` elsewhere, and `default` for anything
/// outside [`CURSOR_KEYWORDS`].
pub(crate) fn keyword(computed: &str, over_text: bool) -> &'static str {
    let last = computed.rsplit(',').next().unwrap_or_default().trim();
    let bare = last.strip_prefix(VENDOR_PREFIX).unwrap_or(last);
    match CURSOR_KEYWORDS
        .iter()
        .copied()
        .find(|keyword| keyword.eq_ignore_ascii_case(bare))
    {
        Some(AUTO) if over_text => TEXT,
        Some(AUTO) | None => DEFAULT,
        Some(keyword) => keyword,
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::keyword;

    #[test_case("pointer", false, "pointer" ; "a_keyword")]
    #[test_case("url(\"x.png\"), move", false, "move" ; "an_image_falls_back_to_its_keyword")]
    #[test_case("url(\"a,b.png\") 4 4, url(c.svg), grab", false, "grab" ; "images_with_commas_fall_back_to_the_last_keyword")]
    #[test_case("url(\"x.png\")", false, "default" ; "an_image_alone")]
    #[test_case("auto", true, "text" ; "auto_over_text")]
    #[test_case("auto", false, "default" ; "auto_elsewhere")]
    #[test_case("url(x.png), auto", true, "text" ; "an_image_falling_back_to_auto_over_text")]
    #[test_case("pointer", true, "pointer" ; "a_keyword_over_text")]
    #[test_case("-webkit-grab", false, "grab" ; "a_vendor_prefixed_keyword")]
    #[test_case("ZOOM-IN", false, "zoom-in" ; "an_upper_case_keyword")]
    #[test_case("", false, "default" ; "nothing")]
    #[test_case("pointer; background: red", false, "default" ; "css_after_a_keyword")]
    #[test_case("hand", false, "default" ; "an_unknown_word")]
    fn a_computed_cursor_shows_only_a_keyword(computed: &str, over_text: bool, shown: &str) {
        assert_eq!(keyword(computed, over_text), shown);
    }
}
