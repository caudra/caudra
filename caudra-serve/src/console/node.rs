//! The block a started `caudra node` prints. On a terminal its hub rows
//! follow each link as it comes up, drops, or pauses.

use super::{COLUMN_GAP, INDENT, Look, Paint, VERSION_SEPARATOR, aligned};
use crate::{LinkPath, LinkPhase, NODE_READY_LINE, VERSION};

const NAME_LABEL: &str = "Name";
const HUBS_LABEL: &str = "Hubs";
const REACHES_LABEL: &str = "Reaches";
const KEYS: &str = "r restart · p pause or resume links · o open on hub · s link status · q quit";
const LINKED: &str = "linked";
const LINKED_OVER_LAN: &str = "linked over LAN";
const LINKED_DIRECTLY: &str = "linked directly";
const LINKED_OVER_TAILSCALE: &str = "linked over Tailscale";
const LINKED_THROUGH_RELAY: &str = "linked through the relay";
const DIALING: &str = "dialing…";
const PAUSED: &str = "paused";
const REVOKED: &str = "revoked this machine";
const REMOVED: &str = "removed this machine";
const FAILED: &str = "failed:";

/// How the link to one hub stands, under the name the node dials it by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HubRow {
    pub(crate) name: String,
    pub(crate) phase: LinkPhase,
    pub(crate) path: Option<LinkPath>,
}

impl HubRow {
    /// The hub's name and how its link stands, as a line of its own.
    pub(crate) fn line(&self) -> String {
        format!("{}: {}", self.name, self.state())
    }

    fn state(&self) -> String {
        match &self.phase {
            LinkPhase::Connected => match self.path {
                None | Some(LinkPath::Local) => LINKED,
                Some(LinkPath::Lan) => LINKED_OVER_LAN,
                Some(LinkPath::Direct) => LINKED_DIRECTLY,
                Some(LinkPath::Tailscale) => LINKED_OVER_TAILSCALE,
                Some(LinkPath::Relay) => LINKED_THROUGH_RELAY,
            }
            .to_owned(),
            LinkPhase::Connecting => DIALING.to_owned(),
            LinkPhase::Disabled => PAUSED.to_owned(),
            LinkPhase::Revoked => REVOKED.to_owned(),
            LinkPhase::Removed => REMOVED.to_owned(),
            LinkPhase::Failed(reason) => format!("{FAILED} {reason}"),
        }
    }

    fn painted_state(&self, paint: Paint) -> String {
        let state = self.state();
        match self.phase {
            LinkPhase::Connected => state,
            LinkPhase::Connecting | LinkPhase::Disabled => paint.dim(&state),
            LinkPhase::Revoked | LinkPhase::Removed | LinkPhase::Failed(_) => paint.warning(&state),
        }
    }
}

/// What a started node prints: [`NODE_READY_LINE`], then the hubs it links
/// to and the directories those hubs reach. [`Look::Styled`] adds the
/// version, the name the node gives hubs, how each link stands, and the
/// keys that drive the node.
pub(crate) struct NodeScreen {
    name: Option<String>,
    hubs: Vec<HubRow>,
    roots: Vec<String>,
    look: Look,
}

impl NodeScreen {
    pub(crate) fn new(
        name: Option<String>,
        hubs: Vec<HubRow>,
        roots: Vec<String>,
        look: Look,
    ) -> Self {
        Self {
            name,
            hubs,
            roots,
            look,
        }
    }

    pub(crate) fn render(&self) -> String {
        match self.look {
            Look::Plain => self.plain(),
            Look::Styled { colour, keys } => self.styled(Paint { colour }, keys),
        }
    }

    fn plain(&self) -> String {
        let hubs = self.hubs.iter().map(|hub| hub.name.clone()).collect();
        [NODE_READY_LINE.to_owned()]
            .into_iter()
            .chain(aligned(&[
                (HUBS_LABEL, hubs),
                (REACHES_LABEL, self.roots.clone()),
            ]))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn styled(&self, paint: Paint, keys: bool) -> String {
        let width = self
            .hubs
            .iter()
            .map(|hub| hub.name.chars().count())
            .max()
            .unwrap_or_default();
        let hubs = self
            .hubs
            .iter()
            .map(|hub| {
                format!(
                    "{:<width$}{COLUMN_GAP}{}",
                    hub.name,
                    hub.painted_state(paint)
                )
            })
            .collect();
        let name = self
            .name
            .as_ref()
            .map(|name| (NAME_LABEL, vec![name.clone()]));
        let rows: Vec<_> = name
            .into_iter()
            .chain([(HUBS_LABEL, hubs), (REACHES_LABEL, self.roots.clone())])
            .collect();
        let mut lines = vec![paint.bold(&format!("{NODE_READY_LINE}{VERSION_SEPARATOR}{VERSION}"))];
        lines.extend(aligned(&rows));
        if keys {
            lines.push(String::new());
            lines.push(format!("{INDENT}{}", paint.dim(KEYS)));
        }
        lines.join("\n")
    }

    /// Takes `hubs` as the links stand now, and answers a line for each hub
    /// whose link changed.
    pub(crate) fn update(&mut self, hubs: Vec<HubRow>) -> Vec<String> {
        let changed = hubs
            .iter()
            .enumerate()
            .filter(|(index, hub)| self.hubs.get(*index) != Some(*hub))
            .map(|(_, hub)| hub.line())
            .collect();
        self.hubs = hubs;
        changed
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const BOX: &str = "box";
    const LAPTOP: &str = "laptop";
    const NAME: &str = "studio";
    const ROOT: &str = "/home/me/projects";
    const REFUSED: &str = "the link storage refused";
    const UNCOLOURED: Look = Look::Styled {
        colour: false,
        keys: true,
    };

    fn row(name: &str, phase: LinkPhase, path: Option<LinkPath>) -> HubRow {
        HubRow {
            name: name.to_owned(),
            phase,
            path,
        }
    }

    fn screen(look: Look) -> NodeScreen {
        NodeScreen::new(
            Some(NAME.to_owned()),
            vec![
                row(BOX, LinkPhase::Connected, Some(LinkPath::Lan)),
                row(LAPTOP, LinkPhase::Connecting, None),
            ],
            vec![ROOT.to_owned()],
            look,
        )
    }

    #[test]
    fn the_plain_block_names_the_hubs_and_roots_alone() {
        assert_eq!(
            screen(Look::Plain).render(),
            format!("{NODE_READY_LINE}\n  Hubs     {BOX}\n           {LAPTOP}\n  Reaches  {ROOT}")
        );
    }

    #[test]
    fn a_terminal_shows_the_name_each_links_state_and_the_keys() {
        assert_eq!(
            screen(UNCOLOURED).render(),
            [
                format!("{NODE_READY_LINE} · {VERSION}"),
                format!("  Name     {NAME}"),
                format!("  Hubs     {BOX}     {LINKED_OVER_LAN}"),
                format!("           {LAPTOP}  {DIALING}"),
                format!("  Reaches  {ROOT}"),
                String::new(),
                format!("  {KEYS}"),
            ]
            .join("\n")
        );
    }

    #[test]
    fn a_terminal_without_keys_or_a_name_shows_neither() {
        let mut screen = screen(Look::Styled {
            colour: false,
            keys: false,
        });
        screen.name = None;

        let printed = screen.render();

        assert!(printed.ends_with(ROOT), "{printed}");
        assert!(!printed.contains(NAME_LABEL), "{printed}");
    }

    #[test_case(LinkPhase::Connected, None, LINKED ; "linked_on_this_machine")]
    #[test_case(LinkPhase::Connected, Some(LinkPath::Direct), LINKED_DIRECTLY ; "linked_directly")]
    #[test_case(LinkPhase::Connected, Some(LinkPath::Tailscale), LINKED_OVER_TAILSCALE ; "linked_over_tailscale")]
    #[test_case(LinkPhase::Connected, Some(LinkPath::Relay), LINKED_THROUGH_RELAY ; "linked_through_the_relay")]
    #[test_case(LinkPhase::Connecting, None, DIALING ; "dialing")]
    #[test_case(LinkPhase::Disabled, None, PAUSED ; "paused")]
    #[test_case(LinkPhase::Revoked, None, REVOKED ; "revoked")]
    #[test_case(LinkPhase::Removed, None, REMOVED ; "removed")]
    fn each_phase_reads_as_its_state(phase: LinkPhase, path: Option<LinkPath>, state: &str) {
        assert_eq!(row(BOX, phase, path).state(), state);
    }

    #[test]
    fn a_failed_link_says_why() {
        let failed = row(BOX, LinkPhase::Failed(REFUSED.to_owned()), None);

        assert_eq!(failed.state(), format!("{FAILED} {REFUSED}"));
    }

    #[test]
    fn colour_dims_a_waiting_link_and_warns_of_a_lost_one() {
        let paint = Paint { colour: true };

        assert_eq!(
            [
                row(BOX, LinkPhase::Connected, None).painted_state(paint),
                row(BOX, LinkPhase::Disabled, None).painted_state(paint),
                row(BOX, LinkPhase::Revoked, None).painted_state(paint),
            ],
            [LINKED.to_owned(), paint.dim(PAUSED), paint.warning(REVOKED)]
        );
    }

    #[test]
    fn an_update_tells_only_the_hubs_whose_link_changed() {
        let mut screen = screen(UNCOLOURED);

        let changed = screen.update(vec![
            row(BOX, LinkPhase::Connected, Some(LinkPath::Lan)),
            row(LAPTOP, LinkPhase::Connected, Some(LinkPath::Tailscale)),
        ]);

        assert_eq!(changed, [format!("{LAPTOP}: {LINKED_OVER_TAILSCALE}")]);
        assert!(
            screen
                .render()
                .contains(&format!("{LAPTOP}  {LINKED_OVER_TAILSCALE}")),
            "{}",
            screen.render()
        );
        assert!(
            screen
                .update(vec![
                    row(BOX, LinkPhase::Connected, Some(LinkPath::Lan)),
                    row(LAPTOP, LinkPhase::Connected, Some(LinkPath::Tailscale)),
                ])
                .is_empty()
        );
    }
}
