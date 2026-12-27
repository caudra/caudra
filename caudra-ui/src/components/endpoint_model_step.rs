//! The model step of `/login` for a decision or embedding endpoint: the
//! model it has now, those its server lists, and whatever name is typed.

use caudra_providers::endpoint_models::ListedModel;
use crossterm::event::{KeyEvent, MouseEvent};
use flume::{Receiver, TryRecvError};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};

use crate::components::list_picker::{ListPicker, PickerAction, PickerItem};
use crate::components::tooltip::Tip;
use crate::repaint::Dirty;

const CURRENT_DETAIL: &str = "current";
const DEFAULT_DETAIL: &str = "default";
const OTHER_SECTION: &str = "Other models";
const TYPED_SECTION: &str = "As typed";
const LOOKING: &str = "Asking the server for its models. You can also type a name.";
const LISTED: &str = "Pick a model, or type a name";
const NONE_LISTED: &str = "The server lists no models for this. Type a name.";
const NOT_LISTED: &str = "Type a name. The models were not listed: ";
const TYPE_A_NAME: &str = "Type a model name";
pub(super) const STOPPED: &str = "the request stopped";

/// What the server lists, or why it did not.
pub(super) type Listing = Result<Vec<ListedModel>, String>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Current,
    /// The protocol's own model, for an endpoint that has none yet.
    Default,
    Listed,
    Typed,
}

pub(super) struct ModelItem {
    pub model: ListedModel,
    origin: Origin,
    label: String,
}

impl ModelItem {
    fn new(model: ListedModel, origin: Origin) -> Self {
        let label = match origin {
            Origin::Typed => format!("Use \"{}\"", model.id),
            Origin::Current | Origin::Default | Origin::Listed => model.id.clone(),
        };
        Self {
            model,
            origin,
            label,
        }
    }

    /// Whether choosing it leaves the endpoint as it is.
    pub fn changes_nothing(&self) -> bool {
        matches!(self.origin, Origin::Current | Origin::Default)
    }
}

impl PickerItem for ModelItem {
    fn label(&self) -> &str {
        &self.label
    }

    fn search_text(&self) -> &str {
        &self.model.id
    }

    fn detail(&self) -> Option<&str> {
        match self.origin {
            Origin::Current => Some(CURRENT_DETAIL),
            Origin::Default => Some(DEFAULT_DETAIL),
            Origin::Listed | Origin::Typed => None,
        }
    }

    fn section(&self) -> Option<&str> {
        match self.origin {
            Origin::Typed => Some(TYPED_SECTION),
            Origin::Listed if !self.model.suggested => Some(OTHER_SECTION),
            Origin::Current | Origin::Default | Origin::Listed => None,
        }
    }
}

pub(super) struct ModelStep {
    picker: ListPicker<ModelItem>,
    current: String,
    origin: Origin,
    models: Vec<ListedModel>,
    listing: Option<Receiver<Listing>>,
    query: String,
}

impl ModelStep {
    /// `chosen` says `current` is the endpoint's own model rather than its
    /// protocol's default.
    pub fn open(title: String, current: &str, chosen: bool, listing: Receiver<Listing>) -> Self {
        let mut step = Self {
            picker: ListPicker::new(),
            current: current.to_owned(),
            origin: if chosen {
                Origin::Current
            } else {
                Origin::Default
            },
            models: Vec::new(),
            listing: Some(listing),
            query: String::new(),
        };
        step.picker.set_empty_text(TYPE_A_NAME);
        step.picker.set_info_text(Some(LOOKING.to_owned()));
        step.picker.open(step.items(), title);
        step
    }

    pub fn refresh(&mut self) -> Dirty {
        let Some(listing) = &self.listing else {
            return Dirty::NO;
        };
        let listed = match listing.try_recv() {
            Ok(listed) => listed,
            Err(TryRecvError::Empty) => return Dirty::NO,
            Err(TryRecvError::Disconnected) => Err(STOPPED.to_owned()),
        };
        self.listing = None;
        let info = match listed {
            Ok(models) if models.is_empty() => NONE_LISTED.to_owned(),
            Ok(models) => {
                self.models = models;
                LISTED.to_owned()
            }
            Err(error) => format!("{NOT_LISTED}{error}"),
        };
        self.picker.set_info_text(Some(info));
        let selected = self
            .picker
            .selected_item()
            .map(|item| (item.model.id.clone(), item.origin));
        self.picker.replace_items(self.items());
        if let Some((id, origin)) = selected
            && !self
                .picker
                .select_item_by(|item| item.model.id == id && item.origin == origin)
        {
            self.picker.select_item_by(|item| item.model.id == id);
        }
        Dirty::YES
    }

    /// The model it has now, the suggested ones, the others, then the typed
    /// name unless a row has it already. A default the server does not list
    /// makes way for the models that fit.
    fn items(&self) -> Vec<ModelItem> {
        let named = |id: &str| ListedModel {
            id: id.to_owned(),
            suggested: false,
            widths: Vec::new(),
        };
        let replaced = self.origin == Origin::Default
            && self.models.iter().any(|model| model.suggested)
            && self.models.iter().all(|model| model.id != self.current);
        let current = (!self.current.is_empty() && !replaced)
            .then(|| ModelItem::new(named(&self.current), self.origin));
        let listed = self
            .models
            .iter()
            .filter(|model| model.id != self.current)
            .map(|model| ModelItem::new(model.clone(), Origin::Listed));
        let mut items: Vec<ModelItem> = current.into_iter().chain(listed).collect();
        let typed = self.query.trim();
        if !typed.is_empty() && items.iter().all(|item| item.model.id != typed) {
            items.push(ModelItem::new(named(typed), Origin::Typed));
        }
        items
    }

    fn follow_query(&mut self) {
        let query = self.picker.search_text();
        if self.picker.is_open() && query != self.query {
            self.query = query;
            self.picker.replace_items(self.items());
            self.select_typed();
        }
    }

    /// The model whose name holds what was typed, else the typed name. The
    /// filter also matches names the letters are only scattered through.
    fn select_typed(&mut self) {
        let typed = self.query.trim().to_lowercase();
        if typed.is_empty() {
            self.picker.select(0);
            return;
        }
        let served = |item: &ModelItem| item.origin != Origin::Typed;
        let name = |item: &ModelItem| item.model.id.to_lowercase();
        let _ = self
            .picker
            .select_item_by(|item| served(item) && name(item) == typed)
            || self
                .picker
                .select_item_by(|item| served(item) && name(item).contains(&typed))
            || self.picker.select_item_by(|item| !served(item));
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> PickerAction<ModelItem> {
        let action = self.picker.handle_key(key);
        self.follow_query();
        action
    }

    pub fn handle_text(&mut self, text: &str, paste: bool) -> bool {
        let handled = self.picker.handle_text(text, paste);
        self.follow_query();
        handled
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) -> PickerAction<ModelItem> {
        self.picker.handle_mouse(event)
    }

    pub fn contains(&self, position: Position) -> bool {
        self.picker.contains(position)
    }

    pub fn scroll(&mut self, delta: i32) {
        self.picker.scroll(delta);
    }

    pub fn tooltip(&self) -> Option<Tip> {
        self.picker.tooltip()
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        self.picker.view(frame, area)
    }

    #[cfg(test)]
    pub fn selected(&self) -> Option<&str> {
        self.picker
            .selected_item()
            .map(|item| item.model.id.as_str())
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyModifiers};
    use flume::bounded;
    use test_case::test_case;

    use super::*;

    const CURRENT: &str = "embed-small";
    const SUGGESTED: &str = "embed-large";
    const OTHER: &str = "chat";
    const TYPED: &str = "embed-l";
    const UNLISTED: &str = "elsewhere";
    const REFUSED: &str = "the key was refused";

    fn models() -> Vec<ListedModel> {
        [(CURRENT, true), (SUGGESTED, true), (OTHER, false)]
            .map(|(id, suggested)| ListedModel {
                id: id.into(),
                suggested,
                widths: Vec::new(),
            })
            .into()
    }

    fn rows(step: &ModelStep) -> Vec<(String, Option<&'static str>)> {
        step.items()
            .iter()
            .map(|item| {
                let section = match item.section() {
                    Some(OTHER_SECTION) => Some(OTHER_SECTION),
                    Some(_) => Some(TYPED_SECTION),
                    None => None,
                };
                (item.model.id.clone(), section)
            })
            .collect()
    }

    fn enter(step: &mut ModelStep) -> String {
        match step.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)) {
            PickerAction::Select(item) => item.model.id,
            _ => panic!("no model was chosen"),
        }
    }

    #[test]
    fn the_current_model_leads_and_a_typed_name_comes_last() {
        let (sent, listing) = bounded(1);
        let mut step = ModelStep::open(String::new(), CURRENT, true, listing);
        assert_eq!(rows(&step), [(CURRENT.to_owned(), None)]);

        sent.send(Ok(models())).unwrap();
        assert_eq!(step.refresh(), Dirty::YES);
        step.handle_text(TYPED, false);

        assert_eq!(
            rows(&step),
            [
                (CURRENT.to_owned(), None),
                (SUGGESTED.to_owned(), None),
                (OTHER.to_owned(), Some(OTHER_SECTION)),
                (TYPED.to_owned(), Some(TYPED_SECTION)),
            ]
        );
        assert_eq!(enter(&mut step), SUGGESTED);
    }

    #[test]
    fn a_list_that_arrives_late_keeps_the_typed_name_chosen() {
        let (sent, listing) = bounded(1);
        let mut step = ModelStep::open(String::new(), CURRENT, true, listing);
        step.handle_text(TYPED, false);
        assert_eq!(step.selected(), Some(TYPED));

        sent.send(Ok(models())).unwrap();
        assert_eq!(step.refresh(), Dirty::YES);

        assert_eq!(enter(&mut step), TYPED);
    }

    #[test_case(true, UNLISTED, UNLISTED; "its_own_model_stays")]
    #[test_case(false, CURRENT, CURRENT; "a_listed_default_stays")]
    #[test_case(false, UNLISTED, CURRENT; "an_unlisted_default_goes")]
    fn enter_never_takes_a_default_the_server_does_not_list(
        chosen: bool,
        current: &str,
        taken: &str,
    ) {
        let (sent, listing) = bounded(1);
        let mut step = ModelStep::open(String::new(), current, chosen, listing);
        assert_eq!(step.selected(), Some(current));

        sent.send(Ok(models())).unwrap();
        assert_eq!(step.refresh(), Dirty::YES);

        assert_eq!(enter(&mut step), taken);
    }

    #[test_case(Ok(Vec::new()), NONE_LISTED; "empty")]
    #[test_case(Err(REFUSED.to_owned()), REFUSED; "refused")]
    fn a_name_can_be_typed_when_nothing_is_listed(listed: Listing, shown: &str) {
        let (sent, listing) = bounded(1);
        let mut step = ModelStep::open(String::new(), "", true, listing);
        sent.send(listed).unwrap();
        assert_eq!(step.refresh(), Dirty::YES);

        assert!(step.picker.info_text().unwrap().contains(shown));
        step.handle_text(TYPED, false);
        assert_eq!(enter(&mut step), TYPED);
    }
}
