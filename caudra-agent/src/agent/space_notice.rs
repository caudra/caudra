//! What an agent is told of the space it works in and of the limits there.
//! General without limits is what a user who has no spaces works in, so
//! nothing is said about it. The space is named only where there are several.
//! A session inside a computer works in the computer's own tree, which has
//! only General, so it hears of the limits alone, each with the space they
//! come from.

use caudra_config::spaces::SpaceView;
use caudra_providers::Message;
use caudra_storage::spaces::GENERAL;

use super::{last_announced, standing_notice};
use crate::prompt::{
    LIMITS_SLOT, SPACE_LIMITS_PROMPT, SPACE_MARKER, SPACE_PROMPT, SPACE_SLOT,
    SPACE_UNLIMITED_PROMPT,
};

/// How much of one part is spelled out. The agent is not offered the tools,
/// models and skills it may not use either way.
const MAX_PART_BYTES: usize = 400;
const ITEM_SEPARATOR: &str = ", ";
const PART_SEPARATOR: &str = "; ";
const LINE_SEPARATOR: &str = "\n";
const MORE: &str = " and more";

/// The block for `view`, unless the transcript already states it.
pub(super) fn notice(history: &[Message], view: &SpaceView) -> Option<Message> {
    let lines = limits(view);
    let unlimited = view.space() == GENERAL && lines.is_empty();
    if unlimited && last_announced(history, &[SPACE_MARKER]).is_none() {
        return None;
    }
    let tree = view.tree();
    let mut says = String::new();
    if tree.is_divided() {
        says += &SPACE_PROMPT.replace(SPACE_SLOT, &tree.path(view.space()));
    }
    if !lines.is_empty() {
        says += &SPACE_LIMITS_PROMPT.replace(LIMITS_SLOT, &lines.join(LINE_SEPARATOR));
    }
    if says.is_empty() {
        says += SPACE_UNLIMITED_PROMPT;
    }
    let text = format!("<system-reminder>\n{SPACE_MARKER}{says}</system-reminder>\n");
    standing_notice(history, SPACE_MARKER, Some(&text))
}

/// One line for each level that limits something.
fn limits(view: &SpaceView) -> Vec<String> {
    let levels = view.limits().levels().iter();
    levels
        .filter(|level| !level.limits().is_empty())
        .map(|level| {
            let parts = level.limits().parts().into_iter();
            let parts: Vec<String> = parts
                .map(|(part, says)| format!("{part} {}", shortened(says)))
                .collect();
            format!("- {}: {}", level.owner(), parts.join(PART_SEPARATOR))
        })
        .collect()
}

fn shortened(mut says: String) -> String {
    if says.len() > MAX_PART_BYTES {
        let end = says.floor_char_boundary(MAX_PART_BYTES);
        says.truncate(says[..end].rfind(ITEM_SEPARATOR).unwrap_or(end));
        says.push_str(MORE);
    }
    says
}

#[cfg(test)]
mod tests {
    use caudra_config::limits::LevelOwner;
    use caudra_config::spaces::SpaceContext;
    use caudra_storage::StateDir;
    use caudra_storage::id::SpaceId;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::limits::Limits;
    use caudra_storage::spaces::{ALL_SPACES, NewSpace, Space};
    use tempfile::TempDir;

    use super::*;

    const ACTOR: &str = "test";
    const RELEASE: &str = "Release";
    const GENERAL_NAME: &str = "\"General\"";
    const ONE_SITE: &str = r#"{"websites":{"only":["docs.rs"]},"budget":{"usd":20.0,"per":"day"}}"#;

    fn parsed(limits: &str) -> Limits {
        serde_json::from_str(limits).unwrap()
    }

    fn text(notice: &Message) -> &str {
        notice.user_text().unwrap()
    }

    #[test]
    fn general_is_stated_only_once_something_is_limited_there() {
        let general = SpaceContext::detached();
        assert!(notice(&[], &general.held()).is_none());

        let limited = general.with_limits("scout", parsed(ONE_SITE)).unwrap();
        let stated = notice(&[], &limited.held()).unwrap();

        let line = "- The task \"scout\": websites only docs.rs; budget $20 a day\n";
        assert!(text(&stated).contains(line), "{}", text(&stated));
    }

    #[test]
    fn a_session_inside_a_computer_hears_of_limits_but_not_of_general() {
        let own = SpaceContext::detached();
        let release = LevelOwner::Space {
            id: SpaceId::generate(),
            name: RELEASE.to_owned(),
        };
        let limited = own.with_level(release, parsed(ONE_SITE)).unwrap();

        let stated = notice(&[], &limited.held()).unwrap();
        assert!(text(&stated).contains("- The space \"Release\": websites only docs.rs"));
        assert!(!text(&stated).contains(GENERAL_NAME));

        let freed = notice(&[stated], &own.held()).unwrap();
        assert!(text(&freed).contains(SPACE_UNLIMITED_PROMPT));
        assert!(!text(&freed).contains(GENERAL_NAME));
    }

    #[test]
    fn a_space_is_stated_again_only_when_it_changed() {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        let database = SessionDatabase::open_state(&state).unwrap();
        let new = NewSpace {
            name: RELEASE.to_owned(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        };
        let release = database.spaces().create(new, ACTOR).unwrap().id;
        let space = SpaceContext::enter(&state, None, release).unwrap();

        let mut history = vec![notice(&[], &space.held()).unwrap()];
        assert!(!text(&history[0]).contains("limits"));
        assert!(notice(&history, &space.shown()).is_none());

        let limit = |space: &mut Space| space.limits = parsed(ONE_SITE);
        let spaces = database.spaces();
        spaces.update(release, None, ACTOR, limit).unwrap();
        history.push(notice(&history, &space.shown()).unwrap());
        assert!(text(&history[1]).contains("websites only docs.rs"));

        let general = SpaceContext::enter(&state, None, GENERAL).unwrap();
        let general = notice(&history, &general.held()).unwrap();
        assert!(text(&general).contains(GENERAL_NAME));
        assert!(!text(&general).contains("docs.rs"));
    }

    #[test]
    fn a_long_list_ends_at_a_whole_item() {
        let list = ["a-long-name"; 50].join(ITEM_SEPARATOR);
        let shown = shortened(list);
        assert!(shown.ends_with("a-long-name and more"), "{shown}");
        assert!(shown.len() < MAX_PART_BYTES + MORE.len());
    }
}
