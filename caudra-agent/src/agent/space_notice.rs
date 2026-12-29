//! What an agent is told of the space it works in and of the limits there.
//! The space is named only where there are several, so a user who has only
//! General, without limits, hears nothing of spaces.
//! A session inside a computer works in the computer's own tree, which has
//! only General, so it hears of the limits alone, each with the space they
//! come from.

use caudra_config::spaces::SpaceView;
use caudra_providers::Message;

use super::{last_announced, standing_notice};
use crate::prompt::{
    CHANGES_ONLY_IN_PROJECTS_PROMPT, LIMITS_SLOT, READ_ONLY_COMMANDS_PROMPT, SPACE_LIMITS_PROMPT,
    SPACE_MARKER, SPACE_PROMPT, SPACE_SLOT, SPACE_UNLIMITED_PROMPT,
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
    let tree = view.tree();
    let silent = !tree.is_divided() && lines.is_empty();
    if silent && last_announced(history, &[SPACE_MARKER]).is_none() {
        return None;
    }
    let mut says = String::new();
    if tree.is_divided() {
        says += &SPACE_PROMPT.replace(SPACE_SLOT, &tree.path(view.space()));
    }
    if !lines.is_empty() {
        let mut limits = lines.join(LINE_SEPARATOR);
        if view.limits().read_only_commands().is_some() {
            limits += READ_ONLY_COMMANDS_PROMPT;
        }
        if view.limits().changes_only_in_projects().is_some() {
            limits += CHANGES_ONLY_IN_PROJECTS_PROMPT;
        }
        says += &SPACE_LIMITS_PROMPT.replace(LIMITS_SLOT, &limits);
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
    use caudra_storage::spaces::GENERAL;
    use caudra_storage::spaces::limits::Limits;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::hold::tests::change;
    use crate::spaces::tests::space;

    const RELEASE: &str = "Release";
    const GENERAL_NAME: &str = "\"General\"";
    const OTHER_NOTICE: &str =
        "<system-reminder>\n# Instructions\n\n## Space\n</system-reminder>\n";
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
        assert!(!text(&stated).contains(READ_ONLY_COMMANDS_PROMPT));
    }

    #[test_case(r#"{"read_only_commands":true}"#, "commands only read-only", &[READ_ONLY_COMMANDS_PROMPT]; "commands")]
    #[test_case(r#"{"changes_only_in_projects":true}"#, "file changes only in projects", &[CHANGES_ONLY_IN_PROJECTS_PROMPT]; "file_changes")]
    #[test_case(r#"{"read_only_commands":true,"changes_only_in_projects":true}"#, "commands only read-only; file changes only in projects", &[READ_ONLY_COMMANDS_PROMPT, CHANGES_ONLY_IN_PROJECTS_PROMPT]; "both")]
    fn the_shortest_limits_are_explained_below_the_list(
        limits: &str,
        listed: &str,
        explained: &[&str],
    ) {
        let limited = SpaceContext::detached().with_limits("scout", parsed(limits));

        let stated = notice(&[], &limited.unwrap().held()).unwrap();

        let explained = explained.concat();
        let says = format!("- The task \"scout\": {listed}{explained}\n\nA call they block");
        assert!(text(&stated).contains(&says), "{}", text(&stated));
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
        let release = space(&state, RELEASE);
        let space = SpaceContext::enter(&state, None, release).unwrap();

        let mut history = vec![notice(&[], &space.held()).unwrap()];
        assert!(!text(&history[0]).contains("limits"));
        history.push(Message::observation(OTHER_NOTICE.to_owned()));
        assert!(notice(&history, &space.shown()).is_none());

        change(&state, release, |space| space.limits = parsed(ONE_SITE));
        history.push(notice(&history, &space.shown()).unwrap());
        assert!(text(&history[2]).contains("websites only docs.rs"));

        let general = SpaceContext::enter(&state, None, GENERAL).unwrap();
        for history in [&history[..], &[]] {
            let general = notice(history, &general.held()).unwrap();
            assert!(text(&general).contains(GENERAL_NAME));
            assert!(!text(&general).contains("docs.rs"));
        }
    }

    #[test]
    fn many_blocked_calls_are_cut_like_one_list() {
        let call = |index| json!({"tool": "shell", "scope": format!("deploy-{index} *")});
        let blocked: Vec<_> = (0..MAX_PART_BYTES).map(call).collect();
        let blocked = serde_json::from_value(json!({"blocked": blocked})).unwrap();
        let limited = SpaceContext::detached().with_limits("scout", blocked);
        let lines = limits(&limited.unwrap().held());
        assert!(lines[0].contains("blocked shell deploy-0 *, shell deploy-"));
        assert!(lines[0].ends_with(MORE), "{}", lines[0]);
        assert!(lines[0].len() < 2 * MAX_PART_BYTES);
    }

    #[test]
    fn a_long_list_ends_at_a_whole_item() {
        let list = ["a-long-name"; 50].join(ITEM_SEPARATOR);
        let shown = shortened(list);
        assert!(shown.ends_with("a-long-name and more"), "{shown}");
        assert!(shown.len() < MAX_PART_BYTES + MORE.len());
    }
}
