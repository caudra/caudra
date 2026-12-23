//! `/provider_accounts`: where every provider's accounts stand, which one requests go
//! to, the order Auto moves conversations across providers in, and the card a
//! spent provider account raises so the user can move elsewhere instead of waiting for
//! it to refill.

use std::mem;

use caudra_config::ClockFormat;
use caudra_config::providers::{SwitchStrategy, SwitchingDef};
use caudra_grab::grab_scope;
use caudra_providers::Billing;
use caudra_providers::provider_accounts::{
    LoginEnd, PoolStatus, ProviderAccountExhaustion, ProviderAccountKind, ProviderAccountStatus,
    ProviderAccountTier, QuotaWindow, SelectionMode, pinnable,
};
use caudra_storage::provider_accounts::{
    AccountIdentity, ProviderAccountName, ProviderAccountSelection,
};
use caudra_workbench::keys::list_end;
use caudra_workbench::text_field::{FieldKind, TextField, TextKey};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use jiff::tz::TimeZone;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::gauge::{CELL_EIGHTHS, GAUGE_CLOSE, GAUGE_OPEN, fill, track};
use super::keybindings::{Bind, key};
use super::list_picker::{FooterBuilder, ListPicker, PickerAction, PickerItem};
use super::tooltip::Tip;
use super::usage_modal::format_reset;
use super::{Hint, Overlay, SubscriptionProvider, format_elapsed};
use crate::components::docs_link::DocsTopic;
use crate::repaint::Cadence;
use crate::theme;

const MAX_VISIBLE: u16 = 10;
const WIDTH_PERCENT: u16 = 80;
const IN_USE_MARK: &str = "●";
const IDLE_MARK: &str = "○";
const MARK_CHARS: usize = 1;
const SEPARATOR: &str = " · ";
/// What a hub provider account's name shows with, as `work (hub)`.
const HUB_SUFFIX: &str = " (hub)";
const HUB_SUBSCRIPTION: &str = "hub subscription";
const HUB_KEY: &str = "hub key";
const HUB_UNREACHABLE: &str = "hub unreachable";
const INDENT: &str = "  ";
const GAUGE_CELLS: usize = 10;
const FULL_PERCENT: f32 = 100.0;
const MILLIS_PER_SECOND: u64 = 1_000;
const CARD_SWITCH_LIMIT: usize = 3;
const RENAME_HINT: &str = "Lowercase letters, digits, - and _, then Enter";
const SIGNED_OUT_HINT: &str = "Signed out. Enter signs in again.";
const LOGIN_ENDED_HINT: &str = "The provider ended this login. Enter signs in again.";
const LOGIN_ENDS_SOON_HINT: &str = "The provider ends this login soon. Sign in again with /login.";
const NO_READING_HINT: &str = "No quota reading yet. Ctrl+R asks for one.";
const METERED_HINT: &str = "Pay per token.";
const FALLBACK_HINT: &str = "Auto moves a session onto it once every subscription is spent.";
const NOT_FALLBACK_HINT: &str =
    "Auto never moves a subscription session onto it unless providers.toml marks it fallback.";
const KEYLESS_HINT: &str = "The provider needs no key.";
const LEND_ONLY: &str = "lend only";
const LEND_ONLY_HINT: &str =
    "Lend only: this machine's sessions never use it. Change it in the web UI or providers.toml.";
const OVERRIDDEN_NOTE: &str = "--account or CAUDRA_ACCOUNT set it for this run.";
const NOT_SAVED: &str = "is not a saved account";
const WAIT: &str = "Wait for it to refill";
const BROWSE: &str = "Choose another account…";
const OTHER_MODEL: &str = "Use another model…";
const TURN_ON_AUTO: &str = "Switch and turn on Auto";
const ORDER_ARROW: &str = " → ";
const ORDER_HINT: &str = "o adds or drops a provider, Alt+↑↓ moves it.";
const SAME_PROVIDER: &str =
    "Select another provider's account: o lets Auto move conversations there.";
/// The group hint for [`MOVE_UP_KEY`] and [`MOVE_DOWN_KEY`].
const ORDER_KEYS: &str = "Ctrl+↑↓";
const TIP_USE: &str = "Pins the selected account so every request goes to it. On a signed-out account, signs in again";
const TIP_AUTO: &str =
    "Turns on Auto: requests move between this provider's accounts as their quotas run low";
const TIP_ADD: &str = "Adds an account for this provider";
const TIP_RENAME: &str = "Renames the selected account";
const TIP_REMOVE: &str =
    "Signs out of the selected account and removes its providers.toml entry. Asks twice";
const TIP_ORDER: &str = "Moves the selected account up or down the order Auto tries";
const TIP_STRATEGY: &str = "Cycles Auto through drain (the account that resets soonest), ordered (top to bottom), and paced (the account furthest ahead of its quota)";
const TIP_THRESHOLDS: &str =
    "Sets the quota left at which Auto moves a conversation off an account";
const TIP_ACROSS: &str = "Adds the selected account's provider to the order Auto moves conversations across, or drops it. Alt+↑↓ moves it";
const TIP_REFRESH: &str = "Asks each subscription for a new quota reading";
const TIP_CLOSE: &str = "Closes the providers list";
const TIP_SAVE_NAME: &str = "Saves the new name";
const TIP_KEEP_NAME: &str = "Keeps the old name and goes back to the list";
const TIP_SAVE_THRESHOLDS: &str = "Saves the thresholds to providers.toml";
const TIP_KEEP_THRESHOLDS: &str = "Keeps the thresholds and goes back to the list";
const THRESHOLDS_HINT: &str = "Two numbers, percent left: switch_below, then prefer_below. 5 20 is the default. 0 1 uses each account until the provider refuses it.";
const THRESHOLDS_FORMAT: &str = "Type two whole numbers, such as 5 20.";
const WARM_SWITCH_WARNING: &str =
    "Each account then runs out mid-conversation, and the switch rebuilds the prompt cache.";
const OVERAGE_WARNING: &str = "A Claude account with extra usage turned on may start paid overage at 100% instead of refusing. Caudra has not verified this.";
const TIP_CARD_SELECT: &str = "Moves between the choices";
const TIP_CARD_CHOOSE: &str = "Takes the highlighted choice";
const TIP_CARD_WAIT: &str = "Closes the card and lets the request wait for the account to refill";

const AUTO_KEY: Bind = letter('a', "a");
const ADD_KEY: Bind = letter('n', "n");
const RENAME_KEY: Bind = letter('r', "r");
const REMOVE_KEY: Bind = letter('d', "d");
const STRATEGY_KEY: Bind = letter('s', "s");
const THRESHOLDS_KEY: Bind = letter('t', "t");
const MOVE_UP_KEY: Bind = Bind {
    code: KeyCode::Up,
    modifiers: KeyModifiers::CONTROL,
    label: "Ctrl+↑",
};
const MOVE_DOWN_KEY: Bind = Bind {
    code: KeyCode::Down,
    modifiers: KeyModifiers::CONTROL,
    label: "Ctrl+↓",
};
const ORDER_KEY: Bind = letter('o', "o");
const PROVIDER_UP_KEY: Bind = Bind {
    code: KeyCode::Up,
    modifiers: KeyModifiers::ALT,
    label: "Alt+↑",
};
const PROVIDER_DOWN_KEY: Bind = Bind {
    code: KeyCode::Down,
    modifiers: KeyModifiers::ALT,
    label: "Alt+↓",
};

const fn letter(char: char, label: &'static str) -> Bind {
    Bind {
        code: KeyCode::Char(char),
        modifiers: KeyModifiers::NONE,
        label,
    }
}

/// What the user asked of the selected provider's accounts, or of the order
/// across providers. The modal changes nothing itself: the app applies it and
/// hands back a fresh [`ProvidersView`].
#[derive(Debug, PartialEq, Eq)]
pub enum ProvidersAction {
    Consumed,
    Closed,
    Copy(String),
    /// `retry` cuts the wait of a request a spent provider account holds up.
    Select {
        selection: ProviderAccountSelection,
        retry: bool,
    },
    /// For the rest of this process only, as `--account` would.
    UseForRun(ProviderAccountName),
    /// `None` adds a provider account; a name signs in to that one again.
    SignIn(Option<ProviderAccountName>),
    Rename {
        from: ProviderAccountName,
        to: ProviderAccountName,
    },
    Remove(ProviderAccountName),
    Move {
        name: ProviderAccountName,
        offset: isize,
    },
    Strategy(SwitchStrategy),
    Thresholds {
        switch_below: u8,
        prefer_below: u8,
    },
    /// The providers Auto moves a conversation across, first to last.
    ProviderOrder(Vec<String>),
    Refresh,
    /// The card's way to the full list.
    Browse,
    /// The card's way to the model picker, for the chat the spent provider account holds up.
    PickModel,
}

/// One provider's pool as `/provider_accounts` lists it.
#[derive(Debug, Clone)]
pub struct ProviderAccounts {
    pub provider: String,
    pub display: String,
    pub pool: PoolStatus,
    /// The provider account this session's last request to it went to.
    pub current: Option<String>,
}

/// Every provider with a provider account, the model's first.
#[derive(Debug, Clone)]
pub struct ProvidersView {
    pub providers: Vec<ProviderAccounts>,
    /// The providers Auto moves a conversation across, empty while it keeps
    /// every conversation on its provider.
    pub order: Vec<String>,
    pub now_ms: u64,
    pub clock: ClockFormat,
}

impl ProvidersView {
    fn pool(&self, provider: &str) -> Option<&ProviderAccounts> {
        self.providers.iter().find(|pool| pool.provider == provider)
    }

    fn display<'a>(&'a self, provider: &'a str) -> &'a str {
        self.pool(provider)
            .map_or(provider, |pool| pool.display.as_str())
    }
}

#[derive(Clone, PartialEq)]
struct RowKey {
    provider: String,
    name: String,
}

struct ProviderAccountRow {
    key: RowKey,
    label: String,
    detail: String,
    info: String,
    tier: ProviderAccountTier,
    signed_out: bool,
}

impl PickerItem for ProviderAccountRow {
    fn label(&self) -> &str {
        &self.label
    }

    fn detail(&self) -> Option<&str> {
        Some(&self.detail)
    }

    fn lead(&self) -> Option<(usize, Style)> {
        Some((MARK_CHARS, tier_style(self.tier)))
    }

    fn is_disabled(&self) -> bool {
        self.signed_out
    }

    fn info(&self) -> Option<&str> {
        Some(&self.info)
    }
}

enum CardChoice {
    Pin(ProviderAccountName),
    Auto,
    ForRun(ProviderAccountName),
    Wait,
    Browse,
    OtherModel,
}

struct CardRow {
    label: String,
    choice: CardChoice,
}

impl PickerItem for CardRow {
    fn label(&self) -> &str {
        &self.label
    }
}

enum EditKind {
    Rename,
    Thresholds,
}

enum Stage {
    List {
        pending_remove: Option<String>,
    },
    Edit {
        kind: EditKind,
        key: RowKey,
        field: Box<TextField>,
    },
    Card(Box<ProviderAccountExhaustion>),
}

struct Flow {
    view: ProvidersView,
    stage: Stage,
}

pub struct ProvidersModal {
    picker: ListPicker<ProviderAccountRow>,
    card: ListPicker<CardRow>,
    flow: Option<Flow>,
    /// The spell of exhaustion whose card the user put away: every retry of
    /// the request reports it again, and none of them should raise it.
    waiting: Option<Box<ProviderAccountExhaustion>>,
}

impl ProvidersModal {
    pub fn new() -> Self {
        Self {
            picker: ListPicker::new()
                .with_max_visible(MAX_VISIBLE)
                .with_width_percent(WIDTH_PERCENT),
            card: ListPicker::new().with_width_percent(WIDTH_PERCENT),
            flow: None,
            waiting: None,
        }
    }

    pub fn open(&mut self, view: ProvidersView) {
        self.card.close();
        self.flow = Some(Flow {
            view,
            stage: Stage::List {
                pending_remove: None,
            },
        });
        self.show_list(None);
    }

    /// Fresh readings for the list on screen, keeping the selection, or for
    /// the next open while the card or a rename has the modal.
    pub fn refresh(&mut self, view: ProvidersView, error: Option<String>) {
        let Some(flow) = &mut self.flow else {
            return;
        };
        let keep = self.picker.selected_item().map(|row| row.key.clone());
        flow.view = view;
        if matches!(flow.stage, Stage::List { .. }) {
            flow.stage = Stage::List {
                pending_remove: None,
            };
            self.show_list(keep.as_ref());
            self.picker.set_error_text(error);
        }
    }

    /// Selects `name` once the list is redrawn, as after a move.
    pub fn select(&mut self, provider: &str, name: &str) {
        self.picker
            .select_item_by(|row| row.key.provider == provider && row.key.name == name);
        self.sync_info();
    }

    pub fn show_error(&mut self, error: String) {
        self.picker.set_error_text(Some(error));
    }

    /// The card a spent provider account raises. Each retry of the request reports the
    /// same spell again, which changes nothing while the card is up or after
    /// the user chose to wait it out.
    pub fn show_exhaustion(&mut self, view: ProvidersView, exhaustion: ProviderAccountExhaustion) {
        let shown = match &self.flow {
            Some(Flow {
                stage: Stage::Card(shown),
                ..
            }) => Some(shown),
            _ => self.waiting.as_ref(),
        };
        if shown.is_some_and(|shown| same_spell(shown, &exhaustion)) {
            return;
        }
        let rows = card_rows(&exhaustion, view.now_ms, view.clock);
        let title = card_title(view.display(&exhaustion.provider), &exhaustion);
        let info = card_info(&exhaustion, view.now_ms, view.clock);
        self.picker.close();
        self.flow = Some(Flow {
            view,
            stage: Stage::Card(Box::new(exhaustion)),
        });
        self.card.set_info_text(Some(info));
        self.card.set_footer_builder(card_footer);
        self.card.open(rows, title);
    }

    /// The provider a key acts on: the selected provider account's, the one being
    /// edited, or the spent one the card is about.
    pub fn provider(&self) -> Option<&str> {
        match &self.flow.as_ref()?.stage {
            Stage::Card(exhaustion) => Some(&exhaustion.provider),
            Stage::Edit { key, .. } => Some(&key.provider),
            Stage::List { .. } => self
                .picker
                .selected_item()
                .map(|row| row.key.provider.as_str()),
        }
    }

    pub fn is_open(&self) -> bool {
        self.flow.is_some()
    }

    pub(crate) fn text_input_active(&self) -> bool {
        matches!(
            self.flow.as_ref().map(|flow| &flow.stage),
            Some(Stage::Edit { .. })
        )
    }

    /// Putting the card away, however it goes, waits out its spell.
    pub fn close(&mut self) {
        if let Some(Flow {
            stage: Stage::Card(shown),
            ..
        }) = self.flow.take()
        {
            self.waiting = Some(shown);
        }
        self.picker.close();
        self.card.close();
    }

    /// A request went through, so the next spell raises its card again.
    pub fn stop_waiting(&mut self) {
        self.waiting = None;
    }

    pub fn contains(&self, pos: Position) -> bool {
        match self.on_card() {
            true => self.card.contains(pos),
            false => self.picker.contains(pos),
        }
    }

    pub fn scroll(&mut self, delta: i32) {
        match self.on_card() {
            true => self.card.scroll(delta),
            false => self.picker.scroll(delta),
        }
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        grab_scope!("providers_modal", area);
        match self.on_card() {
            true => self.card.view(frame, area),
            false => self.picker.view(frame, area),
        }
    }

    pub fn handle_key(&mut self, event: KeyEvent) -> ProvidersAction {
        let Some(flow) = &mut self.flow else {
            return ProvidersAction::Consumed;
        };
        match &mut flow.stage {
            Stage::Card(_) => {
                let action = self.card.handle_key(event);
                self.map_card_action(action)
            }
            Stage::Edit {
                kind: EditKind::Rename,
                ..
            } if event.code == KeyCode::Enter => self.finish_rename(),
            Stage::Edit {
                kind: EditKind::Thresholds,
                ..
            } if event.code == KeyCode::Enter => self.finish_thresholds(),
            Stage::Edit { .. } if event.code == KeyCode::Esc => {
                self.back_to_list();
                ProvidersAction::Consumed
            }
            Stage::Edit { field, .. } => {
                let edit = field.handle_key(event);
                self.picker.mirror_search(field);
                match edit {
                    TextKey::Copy(text) | TextKey::Cut(text) => ProvidersAction::Copy(text),
                    TextKey::Ignored if key::QUIT.matches(event) => {
                        self.close();
                        ProvidersAction::Closed
                    }
                    _ => ProvidersAction::Consumed,
                }
            }
            Stage::List { pending_remove } => {
                let confirming = pending_remove.take();
                if confirming.is_some() {
                    self.picker.set_error_text(None);
                }
                self.list_key(event, confirming)
            }
        }
    }

    pub fn handle_paste(&mut self, text: &str) -> bool {
        self.handle_text(text, true)
    }

    pub fn handle_text(&mut self, text: &str, paste: bool) -> bool {
        match self.flow.as_mut().map(|flow| &mut flow.stage) {
            Some(Stage::Edit { field, .. }) => {
                field.handle_text(text, paste);
                self.picker.mirror_search(field);
                true
            }
            Some(_) => true,
            None => false,
        }
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) -> ProvidersAction {
        match self.flow.as_ref().map(|flow| &flow.stage) {
            None => ProvidersAction::Consumed,
            Some(Stage::Card(_)) => {
                let action = self.card.handle_mouse(event);
                self.map_card_action(action)
            }
            Some(Stage::Edit { .. }) => match self.picker.handle_footer_mouse(event) {
                Some(key) => self.handle_key(key),
                None => ProvidersAction::Consumed,
            },
            Some(Stage::List { .. }) => {
                let action = self.picker.handle_mouse(event);
                let action = self.map_list_action(action);
                self.sync_info();
                action
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn selected_name(&self) -> Option<&str> {
        self.picker.selected_item().map(|row| row.key.name.as_str())
    }

    #[cfg(test)]
    pub(crate) fn card_labels(&self) -> Vec<String> {
        (0..)
            .map_while(|index| self.card.item(index))
            .map(|row| row.label.clone())
            .collect()
    }

    fn on_card(&self) -> bool {
        matches!(
            self.flow.as_ref().map(|flow| &flow.stage),
            Some(Stage::Card(_))
        )
    }

    fn list_key(&mut self, event: KeyEvent, confirming: Option<String>) -> ProvidersAction {
        let selected = self.selected_provider_account().cloned();
        if key::REFRESH.matches(event) {
            return ProvidersAction::Refresh;
        }
        if AUTO_KEY.matches(event) {
            return ProvidersAction::Select {
                selection: ProviderAccountSelection::Auto,
                retry: false,
            };
        }
        if ADD_KEY.matches(event) {
            return ProvidersAction::SignIn(None);
        }
        if STRATEGY_KEY.matches(event) {
            let strategy = match self.selected_pool().map(|pool| pool.pool.strategy) {
                Some(SwitchStrategy::Drain) | None => SwitchStrategy::Ordered,
                Some(SwitchStrategy::Ordered) => SwitchStrategy::Paced,
                Some(SwitchStrategy::Paced) => SwitchStrategy::Drain,
            };
            return ProvidersAction::Strategy(strategy);
        }
        if ORDER_KEY.matches(event) {
            return self.answer_order(toggled_order);
        }
        for (bind, offset) in [(PROVIDER_UP_KEY, -1), (PROVIDER_DOWN_KEY, 1)] {
            if bind.matches(event) {
                return self.answer_order(|view, provider| moved_order(view, provider, offset));
            }
        }
        let Some(provider_account) = selected else {
            return self.forward_to_list(event);
        };
        let row = RowKey {
            provider: self.provider().unwrap_or_default().to_owned(),
            name: provider_account.name.clone(),
        };
        if THRESHOLDS_KEY.matches(event) {
            return self.start_edit(EditKind::Thresholds, row);
        }
        if RENAME_KEY.matches(event) {
            return match orderable(&provider_account) {
                true => self.start_edit(EditKind::Rename, row),
                false => self.refuse(&provider_account),
            };
        }
        if REMOVE_KEY.matches(event) {
            if !orderable(&provider_account) {
                return self.refuse(&provider_account);
            }
            if confirming.as_deref() == Some(provider_account.name.as_str()) {
                return parse_name(&provider_account.name)
                    .map_or(ProvidersAction::Consumed, |name| {
                        ProvidersAction::Remove(name)
                    });
            }
            self.picker.set_error_text(Some(format!(
                "Press d again to sign out of {} and forget it.",
                provider_account.name
            )));
            if let Some(Flow {
                stage: Stage::List { pending_remove },
                ..
            }) = &mut self.flow
            {
                *pending_remove = Some(provider_account.name);
            }
            return ProvidersAction::Consumed;
        }
        for (bind, offset) in [(MOVE_UP_KEY, -1), (MOVE_DOWN_KEY, 1)] {
            if bind.matches(event) {
                if !orderable(&provider_account) {
                    return self.refuse(&provider_account);
                }
                return parse_name(&provider_account.name).map_or(
                    ProvidersAction::Consumed,
                    |name| ProvidersAction::Move { name, offset },
                );
            }
        }
        self.forward_to_list(event)
    }

    /// The list has nothing to search, so it hears only the keys that move
    /// or answer it.
    fn forward_to_list(&mut self, event: KeyEvent) -> ProvidersAction {
        let for_list = matches!(
            event.code,
            KeyCode::Enter
                | KeyCode::Esc
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::PageUp
                | KeyCode::PageDown
        ) && event.modifiers == KeyModifiers::NONE
            || list_end(event, true).is_some()
            || key::QUIT.matches(event);
        if !for_list {
            return ProvidersAction::Consumed;
        }
        let action = self.picker.handle_key(event);
        let action = self.map_list_action(action);
        self.sync_info();
        action
    }

    fn map_list_action(&mut self, action: PickerAction<ProviderAccountRow>) -> ProvidersAction {
        match action {
            PickerAction::Close => {
                self.close();
                ProvidersAction::Closed
            }
            PickerAction::Select(row) => {
                let Some(name) = parse_name(&row.key.name) else {
                    return ProvidersAction::Consumed;
                };
                match row.signed_out {
                    true => ProvidersAction::SignIn(Some(name)),
                    false => ProvidersAction::Select {
                        selection: ProviderAccountSelection::Pinned(name),
                        retry: false,
                    },
                }
            }
            PickerAction::Key(key) => self.handle_key(key),
            PickerAction::Copy(text) => ProvidersAction::Copy(text),
            PickerAction::Consumed | PickerAction::Toggle(..) => ProvidersAction::Consumed,
        }
    }

    fn map_card_action(&mut self, action: PickerAction<CardRow>) -> ProvidersAction {
        match action {
            PickerAction::Close => {
                self.close();
                ProvidersAction::Closed
            }
            PickerAction::Select(row) => {
                if matches!(row.choice, CardChoice::Browse) {
                    self.card.close();
                    self.back_to_list();
                    return ProvidersAction::Browse;
                }
                self.close();
                match row.choice {
                    CardChoice::Pin(name) => ProvidersAction::Select {
                        selection: ProviderAccountSelection::Pinned(name),
                        retry: true,
                    },
                    CardChoice::Auto => ProvidersAction::Select {
                        selection: ProviderAccountSelection::Auto,
                        retry: true,
                    },
                    CardChoice::ForRun(name) => ProvidersAction::UseForRun(name),
                    CardChoice::OtherModel => ProvidersAction::PickModel,
                    CardChoice::Wait | CardChoice::Browse => ProvidersAction::Closed,
                }
            }
            PickerAction::Key(key) => self.handle_key(key),
            PickerAction::Copy(text) => ProvidersAction::Copy(text),
            PickerAction::Consumed | PickerAction::Toggle(..) => ProvidersAction::Consumed,
        }
    }

    fn selected_pool(&self) -> Option<&ProviderAccounts> {
        let provider = &self.picker.selected_item()?.key.provider;
        self.flow.as_ref()?.view.pool(provider)
    }

    fn selected_provider_account(&self) -> Option<&ProviderAccountStatus> {
        let name = &self.picker.selected_item()?.key.name;
        self.selected_pool()?
            .pool
            .provider_accounts
            .iter()
            .find(|provider_account| &provider_account.name == name)
    }

    /// The order a key asks for, or why it cannot have one.
    fn answer_order(
        &mut self,
        change: impl FnOnce(&ProvidersView, &str) -> Result<Vec<String>, String>,
    ) -> ProvidersAction {
        let (Some(flow), Some(row)) = (&self.flow, self.picker.selected_item()) else {
            return ProvidersAction::Consumed;
        };
        match change(&flow.view, &row.key.provider) {
            Ok(order) => ProvidersAction::ProviderOrder(order),
            Err(error) => {
                self.picker.set_error_text(Some(error));
                ProvidersAction::Consumed
            }
        }
    }

    fn refuse(&mut self, provider_account: &ProviderAccountStatus) -> ProvidersAction {
        let source = match (&provider_account.kind, &provider_account.env_var) {
            (ProviderAccountKind::EnvKey, Some(var)) => format!(", it comes from {var}"),
            (ProviderAccountKind::ConfigKey, _) => {
                ", it is the provider's api_key in providers.toml".into()
            }
            _ => String::new(),
        };
        self.picker.set_error_text(Some(format!(
            "{} {NOT_SAVED}{source}.",
            provider_account.name
        )));
        ProvidersAction::Consumed
    }

    fn start_edit(&mut self, kind: EditKind, key: RowKey) -> ProvidersAction {
        let Some(flow) = &mut self.flow else {
            return ProvidersAction::Consumed;
        };
        let (text, title, info, footer): (String, String, String, FooterBuilder) = match kind {
            EditKind::Rename => (
                key.name.clone(),
                format!(" Rename {} ", key.name),
                RENAME_HINT.to_owned(),
                rename_footer,
            ),
            EditKind::Thresholds => {
                let Some(pool) = flow.view.pool(&key.provider) else {
                    return ProvidersAction::Consumed;
                };
                (
                    format!("{} {}", pool.pool.switch_below, pool.pool.prefer_below),
                    format!(" Thresholds for {} ", pool.display),
                    [THRESHOLDS_HINT, &full_drain_warning(&key.provider)].join(" "),
                    thresholds_footer,
                )
            }
        };
        let field = Box::new(TextField::with_text(FieldKind::Line, &text));
        flow.stage = Stage::Edit { kind, key, field };
        self.picker.set_error_text(None);
        self.picker.set_info_text(Some(info));
        self.picker.set_footer_builder(footer);
        self.picker.open(Vec::new(), title);
        if let Some(Flow {
            stage: Stage::Edit { field, .. },
            ..
        }) = &self.flow
        {
            self.picker.mirror_search(field);
        }
        ProvidersAction::Consumed
    }

    fn finish_thresholds(&mut self) -> ProvidersAction {
        let Some(Flow {
            view,
            stage: Stage::Edit { key, field, .. },
        }) = &self.flow
        else {
            return ProvidersAction::Consumed;
        };
        let current = view
            .pool(&key.provider)
            .map(|pool| (pool.pool.switch_below, pool.pool.prefer_below));
        match parse_thresholds(&field.text(), &key.provider) {
            Ok(typed) if Some(typed) == current => {
                self.back_to_list();
                ProvidersAction::Consumed
            }
            Ok((switch_below, prefer_below)) => {
                self.back_to_list();
                ProvidersAction::Thresholds {
                    switch_below,
                    prefer_below,
                }
            }
            Err(error) => {
                self.picker.set_error_text(Some(error));
                ProvidersAction::Consumed
            }
        }
    }

    fn finish_rename(&mut self) -> ProvidersAction {
        let Some(Flow {
            stage: Stage::Edit {
                key: from, field, ..
            },
            ..
        }) = &self.flow
        else {
            return ProvidersAction::Consumed;
        };
        let typed = field.text().trim().to_owned();
        let from = from.name.clone();
        if typed == from {
            self.back_to_list();
            return ProvidersAction::Consumed;
        }
        match (
            ProviderAccountName::new(&from),
            ProviderAccountName::new(&typed),
        ) {
            (Ok(from), Ok(to)) => {
                self.back_to_list();
                ProvidersAction::Rename { from, to }
            }
            (_, Err(error)) => {
                self.picker.set_error_text(Some(error.to_string()));
                ProvidersAction::Consumed
            }
            (Err(_), _) => ProvidersAction::Consumed,
        }
    }

    fn back_to_list(&mut self) {
        let Some(flow) = &mut self.flow else {
            return;
        };
        let keep = match mem::replace(
            &mut flow.stage,
            Stage::List {
                pending_remove: None,
            },
        ) {
            Stage::Edit { key, .. } => Some(key),
            Stage::Card(shown) => {
                self.waiting = Some(shown);
                None
            }
            Stage::List { .. } => None,
        };
        self.show_list(keep.as_ref());
    }

    fn show_list(&mut self, keep: Option<&RowKey>) {
        let Some(flow) = &self.flow else {
            return;
        };
        let view = &flow.view;
        let several = view.providers.len() > 1;
        let rows: Vec<ProviderAccountRow> = view
            .providers
            .iter()
            .flat_map(|pool| {
                pool.pool
                    .provider_accounts
                    .iter()
                    .map(move |provider_account| {
                        provider_account_row(view, pool, provider_account, several)
                    })
            })
            .collect();
        let target = keep.cloned().or_else(|| {
            let pool = view.providers.first()?;
            Some(RowKey {
                provider: pool.provider.clone(),
                name: in_use(pool)?.to_owned(),
            })
        });
        let title = match (several, view.providers.first()) {
            (false, Some(pool)) => format!(" Providers{SEPARATOR}{} ", pool.display),
            _ => " Providers ".to_owned(),
        };
        self.picker.set_error_text(None);
        self.picker.set_footer_builder(list_footer);
        self.picker.open(rows, title);
        if let Some(target) = target {
            self.picker.select_item_by(|row| row.key == target);
        }
        self.sync_info();
    }

    /// The info area follows the selection; each row's own `info` only sizes it.
    fn sync_info(&mut self) {
        let (Some(flow), Some(row)) = (&self.flow, self.picker.selected_item()) else {
            return;
        };
        if !matches!(flow.stage, Stage::List { .. }) {
            return;
        }
        let view = &flow.view;
        let lines = view
            .pool(&row.key.provider)
            .and_then(|pool| {
                let provider_account = pool
                    .pool
                    .provider_accounts
                    .iter()
                    .find(|provider_account| provider_account.name == row.key.name)?;
                Some(info_lines(view, pool, provider_account))
            })
            .unwrap_or_default();
        self.picker.set_info_lines(Some(lines));
    }
}

impl Overlay for ProvidersModal {
    fn docs_topic(&self) -> Option<DocsTopic> {
        Some(DocsTopic::ProviderAccounts)
    }

    fn is_open(&self) -> bool {
        self.is_open()
    }

    fn close(&mut self) {
        self.close();
    }

    fn cadence(&self) -> Cadence {
        match self.on_card() {
            true => self.card.cadence(),
            false => self.picker.cadence(),
        }
    }

    fn tooltip(&self) -> Option<Tip> {
        match self.on_card() {
            true => self.card.tooltip(),
            false => self.picker.tooltip(),
        }
    }
}

fn parse_name(name: &str) -> Option<ProviderAccountName> {
    ProviderAccountName::new(name).ok()
}

fn same_spell(left: &ProviderAccountExhaustion, right: &ProviderAccountExhaustion) -> bool {
    left.provider == right.provider
        && left.provider_account == right.provider_account
        && left.until_ms == right.until_ms
}

/// What `providers.toml` and the credential store hold, so what a rename, a
/// removal or a move can act on.
fn orderable(provider_account: &ProviderAccountStatus) -> bool {
    provider_account.configured
        || matches!(
            provider_account.kind,
            ProviderAccountKind::Subscription | ProviderAccountKind::StoredKey
        )
}

fn in_use(pool: &ProviderAccounts) -> Option<&str> {
    match &pool.pool.selection {
        ProviderAccountSelection::Pinned(name) => Some(name.as_str()),
        ProviderAccountSelection::Auto => pool.current.as_deref(),
    }
}

/// `provider` joins the order last, or leaves it. The first provider to join
/// comes after the model's, so its conversations have somewhere to go.
fn toggled_order(view: &ProvidersView, provider: &str) -> Result<Vec<String>, String> {
    let mut order = view.order.clone();
    if let Some(index) = order.iter().position(|entry| entry == provider) {
        order.remove(index);
        return Ok(order);
    }
    if order.is_empty() {
        let home = view
            .providers
            .first()
            .map(|pool| pool.provider.clone())
            .filter(|home| home != provider)
            .ok_or_else(|| SAME_PROVIDER.to_owned())?;
        order.push(home);
    }
    order.push(provider.to_owned());
    Ok(order)
}

fn moved_order(view: &ProvidersView, provider: &str, offset: isize) -> Result<Vec<String>, String> {
    let mut order = view.order.clone();
    let index = order
        .iter()
        .position(|entry| entry == provider)
        .ok_or_else(|| {
            format!(
                "{} is not in the order across providers. o adds it.",
                view.display(provider)
            )
        })?;
    let target = index
        .checked_add_signed(offset)
        .filter(|target| *target < order.len())
        .unwrap_or(index);
    order.swap(index, target);
    Ok(order)
}

/// Shown only once there is another provider to move to.
fn order_line(view: &ProvidersView) -> Option<String> {
    if view.order.is_empty() {
        let home = view.providers.first()?;
        return (view.providers.len() > 1).then(|| {
            format!(
                "Conversations stay on their provider. o on another provider's account lets Auto move them there once every {} subscription is spent.",
                home.display
            )
        });
    }
    let order: Vec<&str> = view
        .order
        .iter()
        .map(|provider| view.display(provider))
        .collect();
    Some(format!(
        "Across providers: {}, once every subscription of one is spent. {ORDER_HINT}",
        order.join(ORDER_ARROW)
    ))
}

fn tier_style(tier: ProviderAccountTier) -> Style {
    let theme = theme::current();
    match tier {
        ProviderAccountTier::Healthy => theme.tool_success,
        ProviderAccountTier::Low => theme.tool_warning,
        ProviderAccountTier::Spent => theme.error,
    }
}

fn policy_line(pool: &PoolStatus) -> String {
    let line = match &pool.selection {
        ProviderAccountSelection::Pinned(name) => {
            format!("Pinned to {name}: every request goes to it. a turns Auto on.")
        }
        ProviderAccountSelection::Auto if pool.provider_accounts.len() < 2 => {
            "One account: every request goes to it. n adds another.".to_owned()
        }
        ProviderAccountSelection::Auto => {
            let order = match pool.strategy {
                SwitchStrategy::Drain => "uses the one whose quota resets soonest",
                SwitchStrategy::Ordered => "tries them top to bottom",
                SwitchStrategy::Paced => "uses the one furthest ahead of its quota",
            };
            let strategy = pool.strategy.as_str();
            let prefer_below = pool.prefer_below;
            match pool.switch_below {
                0 => format!(
                    "Auto, {strategy}: {order}, moves when the provider refuses an account, or below {prefer_below}% once the prompt cache is cold. {}",
                    full_drain_warning(&pool.provider)
                ),
                switch_below => format!(
                    "Auto, {strategy}: {order}, moves below {switch_below}% left, or below {prefer_below}% once the prompt cache is cold."
                ),
            }
        }
    };
    match pool.overridden {
        true => format!("{line} {OVERRIDDEN_NOTE}"),
        false => line,
    }
}

fn full_drain_warning(provider: &str) -> String {
    match SubscriptionProvider::from_slug(provider) {
        Some(SubscriptionProvider::Anthropic) => format!("{WARM_SWITCH_WARNING} {OVERAGE_WARNING}"),
        _ => WARM_SWITCH_WARNING.to_owned(),
    }
}

/// `switch_below` then `prefer_below`, apart by spaces, a slash or a comma.
fn parse_thresholds(text: &str, provider: &str) -> Result<(u8, u8), String> {
    let numbers: Vec<u8> = text
        .split(|separator: char| separator.is_whitespace() || matches!(separator, '/' | ','))
        .filter(|part| !part.is_empty())
        .map(str::parse)
        .collect::<Result<_, _>>()
        .map_err(|_| THRESHOLDS_FORMAT.to_owned())?;
    let &[switch_below, prefer_below] = numbers.as_slice() else {
        return Err(THRESHOLDS_FORMAT.to_owned());
    };
    SwitchingDef {
        switch_below,
        prefer_below,
        ..SwitchingDef::default()
    }
    .validate(provider)
    .map(|()| (switch_below, prefer_below))
    .map_err(|error| error.to_string())
}

fn provider_account_row(
    view: &ProvidersView,
    pool: &ProviderAccounts,
    provider_account: &ProviderAccountStatus,
    several: bool,
) -> ProviderAccountRow {
    let mark = match in_use(pool) == Some(provider_account.name.as_str()) {
        true => IN_USE_MARK,
        false => IDLE_MARK,
    };
    let info = info_lines(view, pool, provider_account)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let name = match &provider_account.hub_provider_account {
        Some(hub_provider_account) => format!("{hub_provider_account}{HUB_SUFFIX}"),
        None => provider_account.name.clone(),
    };
    let label = match several {
        true => format!("{mark} {}{SEPARATOR}{name}", pool.display),
        false => format!("{mark} {name}"),
    };
    ProviderAccountRow {
        key: RowKey {
            provider: pool.provider.clone(),
            name: provider_account.name.clone(),
        },
        label,
        detail: provider_account_detail(provider_account, view.now_ms),
        info,
        tier: provider_account.tier,
        signed_out: !pinnable(provider_account),
    }
}

pub(crate) fn provider_account_detail(
    provider_account: &ProviderAccountStatus,
    now_ms: u64,
) -> String {
    let masked = provider_account.masked_key.as_deref().unwrap_or_default();
    let AccountIdentity {
        email,
        organization,
        plan,
        ..
    } = &provider_account.identity;
    let mut details = match provider_account.kind {
        ProviderAccountKind::Subscription => {
            vec![plan.clone().unwrap_or_else(|| "subscription".into())]
        }
        ProviderAccountKind::StoredKey => vec![format!("key {masked}")],
        ProviderAccountKind::ConfigKey => vec![format!("key {masked} from providers.toml")],
        ProviderAccountKind::EnvKey => vec![format!(
            "via {}",
            provider_account.env_var.as_deref().unwrap_or_default()
        )],
        ProviderAccountKind::Keyless => vec!["no key needed".into()],
        ProviderAccountKind::SignedOut => vec!["signed out".into()],
        ProviderAccountKind::HubSubscription => {
            vec![plan.clone().unwrap_or_else(|| HUB_SUBSCRIPTION.into())]
        }
        ProviderAccountKind::HubKey => vec![HUB_KEY.into()],
        ProviderAccountKind::HubUnreachable => vec![HUB_UNREACHABLE.into()],
    };
    details.extend(email.as_ref().or(organization.as_ref()).cloned());
    let login_end = provider_account.login_end(now_ms);
    details.extend(login_end.map(|end| end.to_string()));
    if provider_account.fallback {
        details.push("fallback".into());
    }
    if provider_account.lend_only {
        details.push(LEND_ONLY.into());
    }
    details.extend(provider_account.windows.iter().map(|window| {
        format!(
            "{} {}% left",
            window.kind.short_label(),
            left_percent(window, now_ms)
        )
    }));
    match provider_account.blocked_until {
        Some(until_ms) => details.push(format!(
            "blocked for {}",
            format_elapsed(until_ms.saturating_sub(now_ms) / MILLIS_PER_SECOND)
        )),
        None if provider_account.tier == ProviderAccountTier::Spent
            && login_end != Some(LoginEnd::Ended)
            && provider_account.kind != ProviderAccountKind::SignedOut =>
        {
            details.push("spent".into());
        }
        None => {}
    }
    details.join(SEPARATOR)
}

fn left_percent(window: &QuotaWindow, now_ms: u64) -> u8 {
    window.left_percent(now_ms).round().clamp(0.0, FULL_PERCENT) as u8
}

fn info_lines(
    view: &ProvidersView,
    pool: &ProviderAccounts,
    provider_account: &ProviderAccountStatus,
) -> Vec<Line<'static>> {
    let theme = theme::current();
    let dim = theme.status_dim;
    let mut lines = vec![Line::from(policy_line(&pool.pool))];
    lines.extend(order_line(view).map(Line::from));
    let note = |text: &str| Line::from(Span::styled(format!("{INDENT}{text}"), dim));
    if provider_account.kind == ProviderAccountKind::SignedOut {
        lines.push(note(SIGNED_OUT_HINT));
        return lines;
    }
    match provider_account.login_end(view.now_ms) {
        Some(LoginEnd::Ended) => {
            lines.push(note(LOGIN_ENDED_HINT));
            return lines;
        }
        Some(LoginEnd::Soon { .. }) => lines.push(note(LOGIN_ENDS_SOON_HINT)),
        None => {}
    }
    if provider_account.lend_only {
        lines.push(note(LEND_ONLY_HINT));
    }
    if let Some(until_ms) = provider_account.blocked_until {
        lines.push(Line::from(Span::styled(
            format!(
                "{INDENT}Rate limited until {}.",
                format_reset(until_ms, &TimeZone::system(), view.clock)
            ),
            theme.tool_warning,
        )));
    }
    match (provider_account.billing, provider_account.kind) {
        (_, ProviderAccountKind::Keyless) => lines.push(note(KEYLESS_HINT)),
        (Billing::Api, _) => {
            lines.push(note(METERED_HINT));
            lines.push(note(match provider_account.fallback {
                true => FALLBACK_HINT,
                false => NOT_FALLBACK_HINT,
            }));
        }
        (Billing::Subscription, _) if provider_account.windows.is_empty() => {
            lines.push(note(NO_READING_HINT));
        }
        (Billing::Subscription, _) => {
            let width = provider_account
                .windows
                .iter()
                .map(|window| window.kind.label().chars().count())
                .max()
                .unwrap_or_default();
            lines.extend(
                provider_account
                    .windows
                    .iter()
                    .map(|window| quota_line(window, width, view, &pool.pool)),
            );
        }
    }
    lines
}

fn quota_line(
    window: &QuotaWindow,
    width: usize,
    view: &ProvidersView,
    pool: &PoolStatus,
) -> Line<'static> {
    let theme = theme::current();
    let left = left_percent(window, view.now_ms);
    let used = usize::from(100 - left);
    let (filled, cells) = fill(used * GAUGE_CELLS * CELL_EIGHTHS / 100);
    let tier = match left {
        left if left < pool.switch_below => ProviderAccountTier::Spent,
        left if left < pool.prefer_below => ProviderAccountTier::Low,
        _ => ProviderAccountTier::Healthy,
    };
    let mut spans = vec![
        Span::raw(format!("{INDENT}{:<width$} ", window.kind.label())),
        Span::styled(GAUGE_OPEN, theme.status_dim),
        Span::styled(filled, tier_style(tier)),
        Span::styled(track(GAUGE_CELLS.saturating_sub(cells)), theme.status_dim),
        Span::styled(GAUGE_CLOSE, theme.status_dim),
        Span::raw(format!(" {left}% left")),
    ];
    if let Some(reset) = window.resets_at.filter(|reset| *reset > view.now_ms) {
        spans.push(Span::styled(
            format!(
                "{SEPARATOR}resets {}",
                format_reset(reset, &TimeZone::system(), view.clock)
            ),
            theme.status_dim,
        ));
    }
    Line::from(spans)
}

fn card_title(display: &str, exhaustion: &ProviderAccountExhaustion) -> String {
    match exhaustion.mode {
        SelectionMode::Pinned => {
            format!(
                " {display} account {} is spent ",
                exhaustion.provider_account
            )
        }
        SelectionMode::Auto => format!(" Every {display} account is spent "),
    }
}

fn card_info(exhaustion: &ProviderAccountExhaustion, now_ms: u64, clock: ClockFormat) -> String {
    match exhaustion.until_ms.filter(|until| *until > now_ms) {
        Some(until) => format!(
            "The request waits until {} refills, {}.",
            exhaustion.provider_account,
            format_reset(until, &TimeZone::system(), clock)
        ),
        None => format!(
            "The request waits until {} refills.",
            exhaustion.provider_account
        ),
    }
}

fn card_rows(
    exhaustion: &ProviderAccountExhaustion,
    now_ms: u64,
    clock: ClockFormat,
) -> Vec<CardRow> {
    let mut rows = Vec::new();
    let subscriptions = exhaustion
        .alternatives
        .iter()
        .filter(|alternative| alternative.billing == Billing::Subscription)
        .filter_map(|alternative| Some((parse_name(&alternative.name)?, alternative)));
    for (name, alternative) in subscriptions.take(CARD_SWITCH_LIMIT) {
        let label = match alternative.left_percent {
            Some(left) => format!("Switch to {name} ({left}% left)"),
            None => format!("Switch to {name}"),
        };
        rows.push(CardRow {
            label,
            choice: CardChoice::Pin(name),
        });
    }
    if exhaustion.mode == SelectionMode::Pinned && !rows.is_empty() {
        rows.push(CardRow {
            label: TURN_ON_AUTO.into(),
            choice: CardChoice::Auto,
        });
    }
    let metered = exhaustion
        .alternatives
        .iter()
        .filter(|alternative| alternative.billing == Billing::Api)
        .filter_map(|alternative| parse_name(&alternative.name));
    for name in metered {
        rows.push(CardRow {
            label: format!("Use {name} (pay per token) for this run"),
            choice: CardChoice::ForRun(name),
        });
    }
    let wait = match exhaustion.until_ms.filter(|until| *until > now_ms) {
        Some(until) => format!(
            "Wait until {}",
            format_reset(until, &TimeZone::system(), clock)
        ),
        None => WAIT.into(),
    };
    rows.push(CardRow {
        label: wait,
        choice: CardChoice::Wait,
    });
    rows.push(CardRow {
        label: BROWSE.into(),
        choice: CardChoice::Browse,
    });
    rows.push(CardRow {
        label: OTHER_MODEL.into(),
        choice: CardChoice::OtherModel,
    });
    rows
}

fn list_footer() -> Vec<Hint> {
    vec![
        Hint::bind(key::ENTER, "use").tip(TIP_USE),
        Hint::bind(AUTO_KEY, "auto").tip(TIP_AUTO),
        Hint::bind(ADD_KEY, "add").tip(TIP_ADD),
        Hint::bind(RENAME_KEY, "rename").tip(TIP_RENAME),
        Hint::bind(REMOVE_KEY, "remove").tip(TIP_REMOVE),
        Hint::inert(ORDER_KEYS, "order").tip(TIP_ORDER),
        Hint::bind(STRATEGY_KEY, "strategy").tip(TIP_STRATEGY),
        Hint::bind(THRESHOLDS_KEY, "thresholds").tip(TIP_THRESHOLDS),
        Hint::bind(ORDER_KEY, "across providers").tip(TIP_ACROSS),
        Hint::bind(key::REFRESH, "refresh").tip(TIP_REFRESH),
        Hint::bind(key::ESC, "close").tip(TIP_CLOSE),
    ]
}

fn rename_footer() -> Vec<Hint> {
    vec![
        Hint::bind(key::ENTER, "rename").tip(TIP_SAVE_NAME),
        Hint::bind(key::ESC, "cancel").tip(TIP_KEEP_NAME),
    ]
}

fn thresholds_footer() -> Vec<Hint> {
    vec![
        Hint::bind(key::ENTER, "save").tip(TIP_SAVE_THRESHOLDS),
        Hint::bind(key::ESC, "cancel").tip(TIP_KEEP_THRESHOLDS),
    ]
}

fn card_footer() -> Vec<Hint> {
    vec![
        Hint::inert("↑↓", "select").tip(TIP_CARD_SELECT),
        Hint::bind(key::ENTER, "choose").tip(TIP_CARD_CHOOSE),
        Hint::bind(key::ESC, "wait").tip(TIP_CARD_WAIT),
    ]
}

#[cfg(test)]
pub(crate) mod tests {
    use caudra_config::providers::ProviderAccountsConfigError;
    use caudra_providers::provider_accounts::{ProviderAccountAlternative, WindowKind};
    use crossterm::event::{KeyEvent, MouseEventKind};
    use test_case::test_case;

    use super::*;
    use crate::components::input::{CLICK_OR_PRESS, PRESS};

    const PROVIDER: &str = "anthropic";
    const DISPLAY: &str = "Anthropic";
    const OPENAI: &str = "openai";
    const OPENAI_DISPLAY: &str = "OpenAI";
    const PERSONAL: &str = "personal";
    const WORK: &str = "work";
    const API: &str = "api";
    const ENV: &str = "env";
    const ENV_VAR: &str = "ANTHROPIC_API_KEY";
    const NOW_MS: u64 = 1_767_225_600_000;
    const HOUR_MS: u64 = 3_600_000;
    const DEFAULT_THRESHOLDS: &str = "5 20";

    fn provider_account(
        name: &str,
        kind: ProviderAccountKind,
        billing: Billing,
    ) -> ProviderAccountStatus {
        ProviderAccountStatus {
            name: name.into(),
            hub_provider_account: None,
            hub: None,
            kind,
            billing,
            fallback: false,
            lend_only: false,
            configured: false,
            identity: AccountIdentity::default(),
            login_ends_at: None,
            masked_key: None,
            env_var: (kind == ProviderAccountKind::EnvKey).then(|| ENV_VAR.into()),
            windows: Vec::new(),
            observed_at: 0,
            read_at: 0,
            blocked_until: None,
            tier: ProviderAccountTier::Healthy,
            left_percent: None,
            tightest_window: None,
        }
    }

    fn subscription(name: &str) -> ProviderAccountStatus {
        provider_account(
            name,
            ProviderAccountKind::Subscription,
            Billing::Subscription,
        )
    }

    fn provider(
        provider: &str,
        display: &str,
        selection: ProviderAccountSelection,
        provider_accounts: Vec<ProviderAccountStatus>,
    ) -> ProviderAccounts {
        ProviderAccounts {
            provider: provider.into(),
            display: display.into(),
            pool: PoolStatus {
                provider: provider.into(),
                selection,
                overridden: false,
                strategy: SwitchStrategy::Ordered,
                switch_below: 5,
                prefer_below: 20,
                windows: None,
                provider_accounts,
                next: None,
            },
            current: None,
        }
    }

    fn view(
        selection: ProviderAccountSelection,
        provider_accounts: Vec<ProviderAccountStatus>,
    ) -> ProvidersView {
        ProvidersView {
            providers: vec![provider(PROVIDER, DISPLAY, selection, provider_accounts)],
            order: Vec::new(),
            now_ms: NOW_MS,
            clock: ClockFormat::default(),
        }
    }

    /// Anthropic's pool, then OpenAI's, in `order`.
    fn two_providers(order: &[&str]) -> ProvidersView {
        let mut shown = pool();
        shown.providers.push(provider(
            OPENAI,
            OPENAI_DISPLAY,
            ProviderAccountSelection::Auto,
            vec![subscription(PERSONAL)],
        ));
        shown.order = order
            .iter()
            .map(|provider| (*provider).to_owned())
            .collect();
        shown
    }

    fn to_openai(modal: &mut ProvidersModal) {
        for _ in 0..3 {
            down(modal);
        }
        assert_eq!(modal.provider(), Some(OPENAI));
    }

    fn order(providers: &[&str]) -> ProvidersAction {
        ProvidersAction::ProviderOrder(
            providers
                .iter()
                .map(|provider| (*provider).to_owned())
                .collect(),
        )
    }

    #[test_case(&[], ORDER_KEY, order(&[PROVIDER, OPENAI]) ; "o_routes_the_model_provider_to_it")]
    #[test_case(&[PROVIDER, OPENAI], ORDER_KEY, order(&[PROVIDER]) ; "o_drops_it_again")]
    #[test_case(&[PROVIDER, OPENAI], PROVIDER_UP_KEY, order(&[OPENAI, PROVIDER]) ; "alt_up_moves_it_earlier")]
    #[test_case(&[PROVIDER, OPENAI], PROVIDER_DOWN_KEY, order(&[PROVIDER, OPENAI]) ; "alt_down_stops_at_the_end")]
    fn a_key_changes_the_order_across_providers(
        current: &[&str],
        bind: Bind,
        expected: ProvidersAction,
    ) {
        let mut modal = opened(two_providers(current));
        to_openai(&mut modal);

        assert_eq!(press(&mut modal, bind), expected);
    }

    #[test_case(ORDER_KEY ; "the_model_provider_cannot_route_to_itself")]
    #[test_case(PROVIDER_UP_KEY ; "a_provider_outside_the_order_cannot_move")]
    fn an_order_change_that_cannot_apply_is_refused(bind: Bind) {
        let mut modal = opened(two_providers(&[]));

        assert_eq!(press(&mut modal, bind), ProvidersAction::Consumed);
    }

    #[test]
    fn every_provider_is_listed_under_its_name() {
        let mut modal = opened(two_providers(&[]));
        to_openai(&mut modal);

        assert_eq!(modal.selected_name(), Some(PERSONAL));
        assert_eq!(
            modal.picker.selected_item().map(|row| row.label.as_str()),
            Some("○ OpenAI · personal")
        );
    }

    #[test_case(&[], Some("Conversations stay on their provider. o on another provider's account lets Auto move them there once every Anthropic subscription is spent.") ; "off")]
    #[test_case(&[OPENAI, PROVIDER], Some("Across providers: OpenAI → Anthropic, once every subscription of one is spent. o adds or drops a provider, Alt+↑↓ moves it.") ; "on")]
    fn the_order_line_says_where_conversations_go(current: &[&str], expected: Option<&str>) {
        assert_eq!(order_line(&two_providers(current)).as_deref(), expected);
    }

    #[test]
    fn one_provider_has_no_order_line() {
        assert_eq!(order_line(&pool()), None);
    }

    pub(crate) fn pool() -> ProvidersView {
        view(
            ProviderAccountSelection::Auto,
            vec![
                subscription(PERSONAL),
                subscription(WORK),
                provider_account(ENV, ProviderAccountKind::EnvKey, Billing::Api),
            ],
        )
    }

    fn name(name: &str) -> ProviderAccountName {
        ProviderAccountName::new(name).unwrap()
    }

    fn press(modal: &mut ProvidersModal, bind: Bind) -> ProvidersAction {
        modal.handle_key(bind.to_key_event())
    }

    fn down(modal: &mut ProvidersModal) {
        modal.handle_key(KeyEvent::from(KeyCode::Down));
    }

    fn opened(view: ProvidersView) -> ProvidersModal {
        let mut modal = ProvidersModal::new();
        modal.open(view);
        modal
    }

    const SCREEN: Rect = Rect::new(0, 0, 200, 30);
    const HINT_UNEXPLAINED: &str = "every footer hint must say what a click on it does";
    const HINT_NOT_DRAWN: &str = "the footer hint must be on screen to be hovered";

    #[test_case(list_footer ; "list")]
    #[test_case(rename_footer ; "rename")]
    #[test_case(thresholds_footer ; "thresholds")]
    #[test_case(card_footer ; "card")]
    fn every_footer_hint_explains_itself(footer: fn() -> Vec<Hint>) {
        for hint in footer() {
            assert!(hint.has_tip(), "{HINT_UNEXPLAINED}: {}", hint.label());
        }
    }

    /// Where `text` was drawn, searched from the bottom up so the footer is
    /// found before any body line that happens to share a word with it.
    fn drawn_at(modal: &mut ProvidersModal, text: &str) -> Position {
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(
            SCREEN.width,
            SCREEN.height,
        ))
        .unwrap();
        terminal
            .draw(|frame| {
                modal.view(frame, frame.area());
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        (SCREEN.top()..SCREEN.bottom())
            .rev()
            .find_map(|y| {
                let cells: Vec<char> = (SCREEN.left()..SCREEN.right())
                    .map(|x| buffer[(x, y)].symbol().chars().next().unwrap_or(' '))
                    .collect();
                let at = cells
                    .windows(text.chars().count())
                    .position(|window| window.iter().copied().eq(text.chars()))?;
                Some(Position::new(u16::try_from(at).ok()?, y))
            })
            .expect(HINT_NOT_DRAWN)
    }

    #[test_case("remove", TIP_REMOVE, CLICK_OR_PRESS, REMOVE_KEY.label ; "a_key_says_what_its_click_does")]
    #[test_case("order", TIP_ORDER, PRESS, ORDER_KEYS ; "a_group_hint_names_its_keys")]
    fn hovering_a_footer_hint_explains_it(gloss: &str, meaning: &str, how: &str, label: &str) {
        let mut modal = opened(pool());
        let at = drawn_at(&mut modal, gloss);

        modal.handle_mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: at.x,
            row: at.y,
            modifiers: KeyModifiers::NONE,
        });

        let tip = modal.tooltip().expect(HINT_UNEXPLAINED);
        assert_eq!(tip.text, format!("{meaning}\n{how}{label}"));
    }

    #[test]
    fn enter_pins_the_selected_provider_account() {
        let mut modal = opened(pool());
        down(&mut modal);

        assert_eq!(
            press(&mut modal, key::ENTER),
            ProvidersAction::Select {
                selection: ProviderAccountSelection::Pinned(name(WORK)),
                retry: false,
            }
        );
    }

    #[test_case(provider_account(PERSONAL, ProviderAccountKind::SignedOut, Billing::Api) ; "signed_out")]
    #[test_case(ProviderAccountStatus { login_ends_at: Some(NOW_MS), ..subscription(PERSONAL) } ; "login_ended")]
    fn enter_on_a_provider_account_without_a_login_signs_in_to_it(
        provider_account: ProviderAccountStatus,
    ) {
        let mut modal = opened(view(ProviderAccountSelection::Auto, vec![provider_account]));

        assert_eq!(
            press(&mut modal, key::ENTER),
            ProvidersAction::SignIn(Some(name(PERSONAL)))
        );
    }

    #[test]
    fn the_list_opens_on_the_pinned_provider_account() {
        let modal = opened(view(
            ProviderAccountSelection::Pinned(name(WORK)),
            vec![subscription(PERSONAL), subscription(WORK)],
        ));

        assert_eq!(modal.selected_name(), Some(WORK));
    }

    #[test_case(AUTO_KEY, ProvidersAction::Select { selection: ProviderAccountSelection::Auto, retry: false } ; "a_turns_auto_on")]
    #[test_case(ADD_KEY, ProvidersAction::SignIn(None) ; "n_adds_a_provider_account")]
    #[test_case(key::REFRESH, ProvidersAction::Refresh ; "ctrl_r_refreshes")]
    #[test_case(MOVE_DOWN_KEY, ProvidersAction::Move { name: name(PERSONAL), offset: 1 } ; "ctrl_down_moves_later")]
    fn a_key_asks_for_its_change(bind: Bind, expected: ProvidersAction) {
        let mut modal = opened(pool());

        assert_eq!(press(&mut modal, bind), expected);
    }

    #[test_case(SwitchStrategy::Drain, SwitchStrategy::Ordered ; "drain_to_ordered")]
    #[test_case(SwitchStrategy::Ordered, SwitchStrategy::Paced ; "ordered_to_paced")]
    #[test_case(SwitchStrategy::Paced, SwitchStrategy::Drain ; "paced_back_to_drain")]
    fn s_cycles_the_strategy(current: SwitchStrategy, next: SwitchStrategy) {
        let mut shown = pool();
        shown.providers[0].pool.strategy = current;
        let mut modal = opened(shown);

        assert_eq!(
            press(&mut modal, STRATEGY_KEY),
            ProvidersAction::Strategy(next)
        );
    }

    fn typed_thresholds(text: &str) -> (ProvidersModal, ProvidersAction) {
        let mut modal = opened(pool());
        press(&mut modal, THRESHOLDS_KEY);
        for _ in DEFAULT_THRESHOLDS.chars() {
            modal.handle_key(KeyEvent::from(KeyCode::Backspace));
        }
        modal.handle_text(text, false);
        let action = press(&mut modal, key::ENTER);
        (modal, action)
    }

    #[test]
    fn t_opens_the_thresholds_on_their_current_values() {
        let mut modal = opened(pool());

        assert_eq!(press(&mut modal, THRESHOLDS_KEY), ProvidersAction::Consumed);
        assert!(modal.text_input_active());
        assert_eq!(modal.picker.search_text(), DEFAULT_THRESHOLDS);
        assert!(
            modal
                .picker
                .info_text()
                .is_some_and(|info| info.contains(OVERAGE_WARNING))
        );
    }

    #[test_case("0 1", 0, 1 ; "full_drain")]
    #[test_case("10/30", 10, 30 ; "slash")]
    #[test_case(" 2, 15 ", 2, 15 ; "comma")]
    fn typed_thresholds_are_saved(text: &str, switch_below: u8, prefer_below: u8) {
        let (modal, action) = typed_thresholds(text);

        assert_eq!(
            action,
            ProvidersAction::Thresholds {
                switch_below,
                prefer_below,
            }
        );
        assert!(!modal.text_input_active());
    }

    #[test]
    fn unchanged_thresholds_save_nothing() {
        let (modal, action) = typed_thresholds(DEFAULT_THRESHOLDS);

        assert_eq!(action, ProvidersAction::Consumed);
        assert!(!modal.text_input_active());
    }

    #[test_case("abc", THRESHOLDS_FORMAT.to_owned() ; "not_numbers")]
    #[test_case("5", THRESHOLDS_FORMAT.to_owned() ; "one_number")]
    #[test_case("300 400", THRESHOLDS_FORMAT.to_owned() ; "too_large")]
    #[test_case("20 5", ProviderAccountsConfigError::Thresholds { provider: PROVIDER.into(), switch_below: 20, prefer_below: 5 }.to_string() ; "crossed")]
    fn bad_thresholds_are_refused_in_place(text: &str, expected: String) {
        let (modal, action) = typed_thresholds(text);

        assert_eq!(action, ProvidersAction::Consumed);
        assert!(modal.text_input_active());
        assert_eq!(modal.picker.error_text(), Some(expected.as_str()));
    }

    #[test]
    fn escape_keeps_the_thresholds() {
        let mut modal = opened(pool());
        press(&mut modal, THRESHOLDS_KEY);
        modal.handle_text("0", false);

        assert_eq!(press(&mut modal, key::ESC), ProvidersAction::Consumed);
        assert!(!modal.text_input_active());
        assert_eq!(modal.selected_name(), Some(PERSONAL));
    }

    #[test]
    fn removal_takes_a_second_press() {
        let mut modal = opened(pool());

        assert_eq!(press(&mut modal, REMOVE_KEY), ProvidersAction::Consumed);
        assert_eq!(
            press(&mut modal, REMOVE_KEY),
            ProvidersAction::Remove(name(PERSONAL))
        );
    }

    #[test]
    fn another_key_between_the_presses_cancels_the_removal() {
        let mut modal = opened(pool());

        press(&mut modal, REMOVE_KEY);
        down(&mut modal);
        modal.handle_key(KeyEvent::from(KeyCode::Up));

        assert_eq!(press(&mut modal, REMOVE_KEY), ProvidersAction::Consumed);
    }

    #[test_case(REMOVE_KEY ; "remove")]
    #[test_case(RENAME_KEY ; "rename")]
    #[test_case(MOVE_UP_KEY ; "move")]
    fn a_provider_account_from_the_environment_is_left_alone(bind: Bind) {
        let mut modal = opened(pool());
        down(&mut modal);
        down(&mut modal);

        assert_eq!(press(&mut modal, bind), ProvidersAction::Consumed);
        assert!(!modal.text_input_active());
    }

    #[test]
    fn a_rename_answers_with_the_typed_name() {
        let mut modal = opened(pool());
        press(&mut modal, RENAME_KEY);
        assert!(modal.text_input_active());
        for _ in PERSONAL.chars() {
            modal.handle_key(KeyEvent::from(KeyCode::Backspace));
        }
        modal.handle_text(WORK, false);

        assert_eq!(
            press(&mut modal, key::ENTER),
            ProvidersAction::Rename {
                from: name(PERSONAL),
                to: name(WORK),
            }
        );
        assert!(!modal.text_input_active());
    }

    #[test]
    fn letters_never_reach_a_search() {
        let mut modal = opened(pool());

        assert!(modal.handle_text(WORK, false));
        assert_eq!(modal.selected_name(), Some(PERSONAL));
    }

    fn exhaustion(
        mode: SelectionMode,
        alternatives: Vec<ProviderAccountAlternative>,
    ) -> ProviderAccountExhaustion {
        ProviderAccountExhaustion {
            provider: PROVIDER.into(),
            provider_account: PERSONAL.into(),
            mode,
            until_ms: None,
            alternatives,
        }
    }

    fn alternative(
        name: &str,
        billing: Billing,
        left_percent: Option<u8>,
    ) -> ProviderAccountAlternative {
        ProviderAccountAlternative {
            name: name.into(),
            billing,
            left_percent,
            fallback: false,
        }
    }

    #[test_case(
        SelectionMode::Pinned,
        vec![alternative(WORK, Billing::Subscription, Some(88)), alternative(API, Billing::Api, None)],
        &["Switch to work (88% left)", TURN_ON_AUTO, "Use api (pay per token) for this run", WAIT, BROWSE, OTHER_MODEL]
        ; "pinned_offers_the_others_and_auto"
    )]
    #[test_case(
        SelectionMode::Auto,
        vec![alternative(API, Billing::Api, None)],
        &["Use api (pay per token) for this run", WAIT, BROWSE, OTHER_MODEL]
        ; "auto_offers_only_the_key"
    )]
    fn the_card_offers_somewhere_else_to_go(
        mode: SelectionMode,
        alternatives: Vec<ProviderAccountAlternative>,
        expected: &[&str],
    ) {
        let mut modal = ProvidersModal::new();
        modal.show_exhaustion(pool(), exhaustion(mode, alternatives));

        assert_eq!(modal.card_labels(), expected);
    }

    #[test]
    fn choosing_a_card_switch_retries_at_once() {
        let mut modal = ProvidersModal::new();
        modal.show_exhaustion(
            pool(),
            exhaustion(
                SelectionMode::Pinned,
                vec![alternative(WORK, Billing::Subscription, Some(88))],
            ),
        );

        assert_eq!(
            press(&mut modal, key::ENTER),
            ProvidersAction::Select {
                selection: ProviderAccountSelection::Pinned(name(WORK)),
                retry: true,
            }
        );
        assert!(!modal.is_open());
    }

    #[test]
    fn a_card_put_away_stays_down_until_a_request_goes_through() {
        let spent = || exhaustion(SelectionMode::Pinned, Vec::new());
        let mut modal = ProvidersModal::new();
        modal.show_exhaustion(pool(), spent());

        assert_eq!(press(&mut modal, key::ESC), ProvidersAction::Closed);
        modal.show_exhaustion(pool(), spent());
        assert!(!modal.is_open());

        modal.stop_waiting();
        modal.show_exhaustion(pool(), spent());
        assert!(modal.is_open());
    }

    #[test]
    fn browsing_from_the_card_lists_the_provider_accounts() {
        let mut modal = ProvidersModal::new();
        modal.show_exhaustion(pool(), exhaustion(SelectionMode::Auto, Vec::new()));
        modal.handle_key(KeyEvent::from(KeyCode::Down));

        assert_eq!(press(&mut modal, key::ENTER), ProvidersAction::Browse);
        assert!(modal.is_open());
        assert_eq!(modal.selected_name(), Some(PERSONAL));
    }

    #[test_case(None, "One account: every request goes to it. n adds another." ; "a_single_provider_account")]
    #[test_case(Some(SwitchStrategy::Paced), "Auto, paced: uses the one furthest ahead of its quota, moves below 5% left, or below 20% once the prompt cache is cold." ; "paced")]
    #[test_case(Some(SwitchStrategy::Drain), "Auto, drain: uses the one whose quota resets soonest, moves below 5% left, or below 20% once the prompt cache is cold." ; "drain")]
    fn the_policy_line_says_how_requests_are_routed(
        strategy: Option<SwitchStrategy>,
        expected: &str,
    ) {
        let mut shown = match strategy {
            Some(_) => pool(),
            None => view(ProviderAccountSelection::Auto, vec![subscription(PERSONAL)]),
        };
        if let Some(strategy) = strategy {
            shown.providers[0].pool.strategy = strategy;
        }

        assert_eq!(policy_line(&shown.providers[0].pool), expected);
    }

    #[test_case(PROVIDER, true ; "claude_warns_of_overage")]
    #[test_case(OPENAI, false ; "others_warn_of_the_cache")]
    fn full_drain_warns_in_the_policy_line(provider: &str, overage: bool) {
        let mut shown = pool();
        let pool = &mut shown.providers[0].pool;
        pool.provider = provider.into();
        pool.switch_below = 0;
        pool.prefer_below = 1;

        let line = policy_line(pool);

        assert!(
            line.contains("moves when the provider refuses an account, or below 1%"),
            "{line}"
        );
        assert!(line.contains(WARM_SWITCH_WARNING), "{line}");
        assert_eq!(line.contains(OVERAGE_WARNING), overage, "{line}");
    }

    #[test]
    fn the_detail_names_the_quota_left_and_a_block() {
        let mut provider_account = subscription(PERSONAL);
        provider_account.identity.plan = Some("Max".into());
        provider_account.identity.email = Some("me@example.com".into());
        provider_account.windows = vec![QuotaWindow::new(WindowKind::FiveHour, 59.0, None)];
        provider_account.blocked_until = Some(NOW_MS + 2 * HOUR_MS);

        assert_eq!(
            provider_account_detail(&provider_account, NOW_MS),
            "Max · me@example.com · 5h 41% left · blocked for 2h00m"
        );
    }

    #[test_case(None, "subscription" ; "unknown")]
    #[test_case(Some(NOW_MS + 73 * HOUR_MS), "subscription" ; "later")]
    #[test_case(Some(NOW_MS + 5 * HOUR_MS), "subscription · sign in again within 5h" ; "soon")]
    #[test_case(Some(NOW_MS), "subscription · login ended" ; "ended")]
    fn the_detail_says_when_a_login_ends(login_ends_at: Option<u64>, expected: &str) {
        let provider_account = ProviderAccountStatus {
            login_ends_at,
            ..subscription(PERSONAL)
        };

        assert_eq!(provider_account_detail(&provider_account, NOW_MS), expected);
    }

    #[test]
    fn the_detail_says_a_provider_account_is_lend_only() {
        let mut provider_account = subscription(PERSONAL);
        provider_account.lend_only = true;

        assert!(provider_account_detail(&provider_account, NOW_MS).ends_with(LEND_ONLY));
    }
}
