use std::collections::{HashMap, HashSet};
use std::mem;
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[cfg(test)]
use caudra_agent::agent::aside::message_text;
use caudra_agent::agent::aside::{
    AsideChange, AsideDelta, AsideEnd, AsideEvent, AsideQuestion, AsideReply, AsideThread,
    ConversationMark, answer_aside,
};
use caudra_agent::agent::task_runner::WorkflowHostContext;
use caudra_agent::context::{ContextKey, RequestPrefix};
use caudra_agent::session::control::{AsideAdmission, AsidePrompt, AsideRequest, Controller};
use caudra_agent::{
    AgentEvent, CancelToken, CancelTrigger, DoneReason, Envelope, EventSender, HistorySnapshot,
};
use caudra_providers::{CacheKey, ImageSource, Message, Role, format_tokens, project_messages};
use caudra_storage::id::SessionRef;
use caudra_storage::media::MediaStore;
use crossterm::event::{KeyCode, KeyEvent, MouseEvent};
use flume::{Receiver, Sender, TryRecvError};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};

use crate::chat::Chat;
use crate::components::command::{ASIDE_CATCHUP, ASIDE_NEW, CommandAction};
use crate::components::input::{InputBox, InputState, Submission, image_chip_label};
use crate::components::keybindings::key;
use crate::components::paste_editor::PasteEditorTarget;
use crate::components::side_transcript::{MOVED_ON_NOTE, SideAction, SideFooter, SideTranscript};
use crate::components::status_bar::context_share;
use crate::components::tooltip::Tip;
use crate::components::{DisplayMessage, DisplayRole, Overlay};
use crate::image::try_parse_image_path;
use crate::inline_image::ImageRef;
use crate::input_document::{InputDraft, PasteId};
use crate::repaint::{Cadence, Dirty};

use super::image_paste::ImageLoad;
use super::{App, COPIED_SELECTION, HISTORY_UNREADABLE, PermissionRouting};

const TITLE: &str = " /btw · Side conversation ";
const CLARIFICATION_TITLE: &str = " /btw · Clarify questions ";
const CHAT_NAME: &str = "/btw";
/// What the permission prompt says asked, for a call a side question made.
pub(super) const PERMISSION_ORIGIN: &str = "/btw";
const STOPPED_NOTE: &str = "Stopped.";
/// Heads a question another controller of the session asked.
pub(super) const ASKED_FROM_PREFIX: &str = "Asked from ";
pub(super) const NOT_IN_BTW: &str = " does not run in /btw";
pub(super) const STILL_ANSWERING: &str = "/btw is still answering. Send this once it finishes.";
pub(super) const BACKGROUND_ANSWERED: &str = "/btw answered in the background";
pub(super) const BACKGROUND_FAILED: &str = "/btw stopped in the background without an answer";
const REOPEN_PREFIX: &str = ". Press ";
const REOPEN_SUFFIX: &str = " in its chat to read it";
pub(super) const RUN_LOST: &str = "The side question stopped without an answer";
pub(super) const PROMPT_INITIALIZING: &str = "System prompt is still initializing";
pub(super) const TASK_HISTORY_UNAVAILABLE: &str =
    "This task's conversation is not loaded, so /btw cannot read it";
/// Drawn where the thread's snapshot of the conversation ends, so the reader
/// can tell what the side question could and could not see.
pub(crate) const BTW_CUTOFF_MARKER: &str = "/btw reads the conversation up to here";
/// The window's pinned header: what the window is, then where it forks.
pub(super) const HEADER_INTRO: &str =
    "Side conversation · read-only tools · nothing here enters the conversation it reads";
const HEADER_SEPARATOR: &str = " · ";
pub(super) const MAIN_SOURCE: &str = "main";
pub(super) const TASK_SOURCE_PREFIX: &str = "task ";
pub(super) const PENDING_PREFIX: &str = "Forks ";
pub(super) const PENDING_SUFFIX: &str = " when you send";
pub(super) const FORKED_PREFIX: &str = "Forked from ";
pub(super) const MOVED_ON_SUFFIX: &str = " has moved on since";

pub(super) const CATCHUP_HEADER: &str = "Catch me up";
pub(super) const NOTHING_TO_CATCH_UP: &str = "Nothing to catch up on yet";
pub(super) const CATCHUP_FOCUS_PREFIX: &str = "\n\nFocus on: ";
pub(super) const CATCHUP_PROMPT: &str = "I've lost track of this session. I've been away, or busy \
with other sessions. Bring me up to speed from the conversation so far, so I can carry on without \
rereading it.

Open with one or two sentences: what we are trying to achieve, and where things stand right now.

Then use these short sections, in this order, and leave out any that would be empty:
- **Needs you**: anything waiting on me, such as an unanswered question, a decision, an approval, \
a plan to review, or a failure only I can unblock. Say exactly what I have to decide and what the \
options are.
- **Now**: what the agent was doing where the conversation ends, and what it was about to do next.
- **Done**: what is finished, stated concretely (files, commands, commits, test results). Mark \
anything that was claimed but not verified.
- **Decided**: choices already settled and the reason for each, so I don't reopen them. Quote my \
own words where I made the call.
- **Open**: failures, risks, and loose ends that are still unresolved.

Give more weight to what happened since my last message than to early turns, and drop anything \
that no longer matters. Don't retell the session turn by turn. Name things exactly (files, \
branches, commands, errors) rather than describing them. Keep it to about 200 words unless the \
session really needs more. If the conversation doesn't make something clear, say so instead of \
guessing.";

/// How often a run nobody is watching is drained.
pub(super) const BACKGROUND_POLL: Duration = Duration::from_millis(250);
/// Where a side thread forks: the conversation it reads, how full that
/// conversation's window is, and the model the thread asks.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ForkPoint {
    source: String,
    context: Option<(u32, u32)>,
    model: String,
}

pub(super) enum ForkState {
    /// No question sent yet: the thread reads the conversation when one is.
    Pending,
    Forked,
    /// The conversation grew past what the thread read.
    MovedOn,
}

/// The rows pinned above a side thread.
pub(super) fn fork_header(fork: &ForkPoint, state: ForkState) -> Vec<String> {
    let source = &fork.source;
    let mut where_from = match state {
        ForkState::Pending => format!("{PENDING_PREFIX}{source}{PENDING_SUFFIX}"),
        ForkState::Forked | ForkState::MovedOn => format!("{FORKED_PREFIX}{source}"),
    };
    if let Some((used, window)) = fork.context {
        where_from.push_str(&format!(
            "{HEADER_SEPARATOR}{}/{} ({}%)",
            format_tokens(used),
            format_tokens(window),
            context_share(used, window)
        ));
    }
    where_from.push_str(&format!("{HEADER_SEPARATOR}{}", fork.model));
    if matches!(state, ForkState::MovedOn) {
        where_from.push_str(&format!("{HEADER_SEPARATOR}{source}{MOVED_ON_SUFFIX}"));
    }
    vec![HEADER_INTRO.to_owned(), where_from]
}

/// Where a side question reads a conversation from, held as one load so the
/// messages and the mark that describes them cannot disagree.
enum BtwSource {
    Live(Arc<HistorySnapshot>),
    Kept(Arc<Vec<Message>>),
}

impl BtwSource {
    fn mark(&self) -> ConversationMark {
        match self {
            Self::Live(snapshot) => ConversationMark::live(snapshot),
            Self::Kept(messages) => ConversationMark::kept(messages.len()),
        }
    }

    fn messages(&self) -> Result<Vec<Message>, String> {
        match self {
            Self::Live(snapshot) => project_messages(&snapshot.messages)
                .map_err(|error| format!("{HISTORY_UNREADABLE}{error}")),
            Self::Kept(messages) => Ok(Vec::clone(messages)),
        }
    }
}

/// The side conversation the window shows, and where it forked as its base
/// was read. Closing the window keeps it until it is cleared or the session
/// changes.
pub(crate) struct BtwThread {
    /// What attached clients know the thread by.
    pub(super) id: u64,
    aside: AsideThread,
    fork: ForkPoint,
    /// The transcript already says the conversation moved on past it.
    moved_on: bool,
}

impl BtwThread {
    fn new(
        id: u64,
        prefix: Arc<RequestPrefix>,
        messages: Vec<Message>,
        mark: ConversationMark,
        fork: ForkPoint,
    ) -> Self {
        Self {
            id,
            aside: AsideThread::new(prefix, messages, mark),
            fork,
            moved_on: false,
        }
    }

    fn rebase(
        &mut self,
        prefix: Arc<RequestPrefix>,
        base: Vec<Message>,
        mark: ConversationMark,
        fork: ForkPoint,
    ) {
        self.aside.rebase(prefix, base, mark);
        self.fork = fork;
        self.moved_on = false;
    }

    /// The text of every message the next question extends.
    #[cfg(test)]
    pub(super) fn base_texts(&self) -> Vec<String> {
        self.messages().iter().filter_map(message_text).collect()
    }

    /// The model the thread asks and the cache it reads.
    #[cfg(test)]
    pub(super) fn route(&self) -> (String, Option<&CacheKey>) {
        let prefix = self.prefix();
        (prefix.model.spec(), prefix.cache_key.as_ref())
    }
}

impl Deref for BtwThread {
    type Target = AsideThread;

    fn deref(&self) -> &AsideThread {
        &self.aside
    }
}

impl DerefMut for BtwThread {
    fn deref_mut(&mut self) -> &mut AsideThread {
        &mut self.aside
    }
}

/// A side question's window, the conversation it asks about, and the thread
/// it keeps once the first question is sent.
pub(crate) struct SideQuestion {
    /// The task whose conversation it reads, `None` for the main one.
    task: Option<String>,
    window: SideTranscript,
    thread: Option<BtwThread>,
    /// The question form a clarification is about, as the window last showed
    /// it. Only a clarification has one.
    context: Option<String>,
}

impl SideQuestion {
    fn new(task: Option<String>, mut window: SideTranscript) -> Self {
        window.open();
        Self {
            task,
            window,
            thread: None,
            context: None,
        }
    }

    /// Says once under the last answer that the conversation moved on since.
    fn note_moved_on(&mut self) {
        if let Some(thread) = self.thread.as_mut()
            && !thread.moved_on
        {
            thread.moved_on = true;
            self.window.push_notice(MOVED_ON_NOTE);
        }
    }
}

/// The side question a run answers: a clarification, which is only ever
/// shown, or the thread a conversation keeps, shown or closed.
#[derive(Clone, PartialEq, Eq)]
struct RunOwner {
    task: Option<String>,
    clarifying: bool,
}

impl RunOwner {
    fn of(side: &SideQuestion) -> Self {
        Self {
            task: side.task.clone(),
            clarifying: side.context.is_some(),
        }
    }
}

/// The side question being answered. Dropping it stops the run. Closing the
/// window of a thread does not: the run goes on and settles into the thread
/// its conversation keeps.
struct AsideRun {
    id: u64,
    owner: RunOwner,
    thread: u64,
    controller: Option<Controller>,
    reply: Receiver<AsideReply>,
    completion: Option<Sender<AsideReply>>,
    /// The approvals it waits on, which go with it.
    approvals: HashSet<String>,
    _stop: CancelTrigger,
}

impl AsideRun {
    fn track_approval(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::PermissionRequest(request) => {
                self.approvals.insert(request.id.clone());
            }
            AgentEvent::PermissionRequestResolved { request_id, .. } => {
                self.approvals.remove(request_id);
            }
            _ => {}
        }
    }
}

/// Every side question: the one shown, or the clarification kept behind its
/// form, and the ones closed and kept per conversation. Runs report on one
/// channel, so a run's spend is billed even after its window has gone.
pub(crate) struct Btw {
    side: Option<SideQuestion>,
    parked: HashMap<Option<String>, SideQuestion>,
    run: Option<AsideRun>,
    sender: Sender<Envelope>,
    events: Receiver<Envelope>,
    runs: u64,
    threads: u64,
    /// Pictures still loading, each for the side question it was pasted into.
    images: Vec<(RunOwner, ImageLoad)>,
}

impl Default for Btw {
    fn default() -> Self {
        let (sender, events) = flume::unbounded();
        Self {
            side: None,
            parked: HashMap::new(),
            run: None,
            sender,
            events,
            runs: 0,
            threads: 0,
            images: Vec::new(),
        }
    }
}

impl Btw {
    pub(crate) fn is_running(&self) -> bool {
        self.run.is_some()
    }

    /// The side question `owner` names, shown or kept.
    fn owner_mut(&mut self, owner: &RunOwner) -> Option<&mut SideQuestion> {
        match self.side.as_mut() {
            Some(side) if RunOwner::of(side) == *owner => Some(side),
            _ if owner.clarifying => None,
            _ => self.parked.get_mut(&owner.task),
        }
    }

    /// The side question the live run answers.
    fn run_side_mut(&mut self) -> Option<&mut SideQuestion> {
        let owner = self.run.as_ref()?.owner.clone();
        self.owner_mut(&owner)
    }

    /// Whether the live run answers the side question shown.
    fn runs_shown(&self) -> bool {
        self.run.as_ref().is_some_and(|run| {
            self.side
                .as_ref()
                .is_some_and(|side| RunOwner::of(side) == run.owner)
        })
    }

    fn awaits_approval(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|run| !run.approvals.is_empty())
    }

    pub(crate) fn is_clarifying(&self) -> bool {
        self.side
            .as_ref()
            .is_some_and(|side| side.context.is_some())
    }

    pub(crate) fn text_input_active(&self) -> bool {
        self.side
            .as_ref()
            .is_some_and(|side| side.window.text_input_active())
    }

    pub(crate) fn handle_text(&mut self, text: &str, paste: bool) -> bool {
        self.is_open()
            && self
                .side
                .as_mut()
                .is_some_and(|side| side.window.handle_text(text, paste))
    }

    pub(crate) fn contains(&self, pos: Position) -> bool {
        self.is_open()
            && self
                .side
                .as_ref()
                .is_some_and(|side| side.window.contains(pos))
    }

    pub(crate) fn scroll_at(&mut self, at: Position, delta: i32) {
        if let Some(side) = self.side.as_mut() {
            side.window.scroll_at(at, delta);
        }
    }

    pub(crate) fn view(&mut self, frame: &mut Frame, area: Rect, ghost: Option<&str>) -> Rect {
        self.side
            .as_mut()
            .map_or_else(Rect::default, |side| side.window.view(frame, area, ghost))
    }

    /// The composer keys type into: the shown window's while it takes text,
    /// `fallback` otherwise.
    pub(super) fn composer_or<'a>(&'a mut self, fallback: &'a mut InputBox) -> &'a mut InputBox {
        match self
            .side
            .as_mut()
            .filter(|side| side.window.text_input_active())
        {
            Some(side) => side.window.composer_mut(),
            None => fallback,
        }
    }

    /// The shown window's composer, while it takes text.
    pub(super) fn composer(&self) -> Option<&InputBox> {
        self.window()?.composer()
    }

    /// Every composer a thread keeps, shown or closed, so each resolves
    /// mentions and commits as the session's own does.
    pub(super) fn composers_mut(&mut self) -> impl Iterator<Item = &mut InputBox> {
        self.side
            .iter_mut()
            .chain(self.parked.values_mut())
            .map(|side| side.window.composer_mut())
    }

    fn handle_key(&mut self, key: KeyEvent) -> SideAction {
        self.side
            .as_mut()
            .map_or(SideAction::Ignored, |side| side.window.handle_key(key))
    }

    fn handle_mouse(&mut self, event: MouseEvent, cwd: &Path) -> SideAction {
        self.side.as_mut().map_or(SideAction::Ignored, |side| {
            side.window.handle_mouse(event, cwd)
        })
    }

    fn thread_mut(&mut self) -> Option<&mut BtwThread> {
        self.side.as_mut()?.thread.as_mut()
    }

    #[cfg(test)]
    pub(crate) fn thread(&self) -> Option<&BtwThread> {
        self.side.as_ref()?.thread.as_ref()
    }

    pub(crate) fn window(&self) -> Option<&SideTranscript> {
        self.side.as_ref().map(|side| &side.window)
    }

    fn window_mut(&mut self) -> Option<&mut SideTranscript> {
        self.side.as_mut().map(|side| &mut side.window)
    }

    #[cfg(test)]
    pub(crate) fn has_parked(&self) -> bool {
        !self.parked.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn sender(&self) -> &Sender<Envelope> {
        &self.sender
    }
}

impl Overlay for Btw {
    fn is_open(&self) -> bool {
        self.side.as_ref().is_some_and(|side| side.window.is_open())
    }

    /// Hides the window. What closing means for the thread it shows, the app
    /// settles on its next tick.
    fn close(&mut self) {
        if let Some(side) = self.side.as_mut() {
            side.window.close();
        }
    }

    /// A run whose window is closed still reports, so the app keeps
    /// reading it.
    fn cadence(&self) -> Cadence {
        Cadence::any([
            self.side
                .as_ref()
                .map_or(Cadence::IDLE, |side| side.window.cadence()),
            Cadence::when(
                self.run.is_some() && !self.runs_shown(),
                Cadence::polling(BACKGROUND_POLL),
            ),
        ])
    }

    fn tooltip(&self) -> Option<Tip> {
        self.side.as_ref()?.window.tooltip()
    }
}

/// `text`, asked with what `submission` attached.
fn aside_question(submission: &Submission, text: String) -> AsideQuestion {
    AsideQuestion {
        text,
        images: submission.images.clone(),
        mentions: submission.mentions.clone(),
        commits: submission.commits.clone(),
    }
}

/// The label `/catchup` shows for the question it asks, narrowed to `focus`.
fn catchup_question(focus: &str) -> (String, String) {
    match focus.is_empty() {
        true => (CATCHUP_HEADER.to_owned(), CATCHUP_PROMPT.to_owned()),
        false => (
            format!("{CATCHUP_HEADER}: {focus}"),
            format!("{CATCHUP_PROMPT}{CATCHUP_FOCUS_PREFIX}{focus}"),
        ),
    }
}

/// Whether the thread reads a conversation with a prompt in it to catch up on.
fn reads_a_prompt(thread: &BtwThread) -> bool {
    thread
        .messages()
        .iter()
        .any(|message| matches!(message.role, Role::User))
}

/// What the status bar says when a run ends behind a closed window.
pub(super) fn background_flash(outcome: &str) -> String {
    format!(
        "{outcome}{REOPEN_PREFIX}{}{REOPEN_SUFFIX}",
        key::ASK_BTW.label
    )
}

/// [`answer_aside`] off the UI thread, owning what it reads.
async fn ask_aside(
    host: Arc<WorkflowHostContext>,
    prefix: Arc<RequestPrefix>,
    messages: Vec<Message>,
    store: MediaStore,
    events: EventSender,
    cancel: CancelToken,
    question: AsideQuestion,
) -> AsideReply {
    answer_aside(&host, &prefix, messages, &store, events, cancel, question).await
}

impl App {
    fn btw_window(&self, title: &'static str, footer: SideFooter) -> SideTranscript {
        let chat = Chat::new(
            CHAT_NAME.to_owned(),
            Path::new(&self.state.session.cwd),
            self.ui_config.clone(),
            self.lua_event_handle.clone(),
        );
        SideTranscript::new(title, footer, chat).with_composer(self.input_box.aside())
    }

    pub(super) fn open_question_btw(&mut self) {
        if !self.question_form.is_open() {
            return;
        }
        let asker = self.question_asker();
        if self.btw_prompt_for(asker.as_deref()).is_none() {
            self.flash(PROMPT_INITIALIZING.into());
            return;
        }
        self.close_extract();
        if self.btw.is_clarifying() {
            let _ = self.poll_btw_run();
        } else {
            self.close_btw();
        }
        self.autoscroll = None;
        self.selection_state = None;
        let context = self.question_form.clarification_context();
        if self.btw.side.is_none() {
            let window = self.btw_window(CLARIFICATION_TITLE, SideFooter::Clarify);
            self.btw.side = Some(SideQuestion::new(asker, window));
        }
        let Some(side) = self.btw.side.as_mut() else {
            return;
        };
        if side.context.as_ref() != Some(&context) {
            side.window.push_notice(context.clone());
            side.context = Some(context);
        }
        side.window.open();
        let _ = self.refresh_btw_header();
    }

    /// `F2`: the thread this conversation kept, or an empty `/btw` that reads
    /// the conversation only once the first question is sent, so the answer
    /// sees everything up to then.
    pub(super) fn open_btw_prompt(&mut self) {
        let task = self.active_subagent_id().map(str::to_owned);
        if self.btw_prompt_for(task.as_deref()).is_none() {
            self.flash(PROMPT_INITIALIZING.into());
            return;
        }
        self.close_extract();
        self.close_btw();
        self.autoscroll = None;
        self.selection_state = None;
        match self.resume_btw(task.clone()) {
            Ok(true) => {}
            Ok(false) => {
                let window = self.btw_window(TITLE, SideFooter::Ask);
                self.btw.side = Some(SideQuestion::new(task, window));
            }
            Err(error) => self.status_bar.flash(error),
        }
        let _ = self.refresh_btw_header();
    }

    pub(super) fn discard_question_btw(&mut self) {
        if self.btw.is_clarifying() {
            self.close_btw();
        }
    }

    /// Takes the side question off the screen. A side thread is kept for its
    /// conversation, and its answer goes on streaming into it, unless it
    /// waits on an approval nobody would see. A clarification is not kept,
    /// so its run stops.
    pub(super) fn close_btw(&mut self) {
        if self.btw.runs_shown() && (self.btw.is_clarifying() || self.btw.awaits_approval()) {
            self.stop_btw_run();
        }
        self.close_btw_dropdowns();
        let Some(mut side) = self.btw.side.take() else {
            return;
        };
        side.window.close();
        self.unmark_btw_cutoff(side.task.as_deref());
        if side.context.is_none() {
            self.btw.parked.insert(side.task.clone(), side);
        }
    }

    /// The window closed itself. A clarification stays behind its form,
    /// stopped; anything else is closed.
    fn btw_closed(&mut self) {
        match self.btw.is_clarifying() {
            true if self.btw.runs_shown() => self.stop_btw_run(),
            true => {}
            false => self.close_btw(),
        }
    }

    /// The popups over the composer take the keys they have a use for, as
    /// they do over the session's own composer: the `@` and `#` popups, then
    /// the slash palette. The window takes the rest. The paste chord attaches
    /// the picture on the clipboard.
    pub(super) fn handle_btw_key(&mut self, key: KeyEvent) {
        if key::PASTE.matches(key) && self.btw.text_input_active() {
            return self.paste_btw_clipboard_image();
        }
        let mention = self.mention_popup.handle_key(key);
        if self.handle_mention_action(mention).is_some() {
            return;
        }
        let commit = self.commit_popup.handle_key(key);
        if self.handle_commit_action(commit).is_some() {
            return;
        }
        match self.btw_palette.handle_key(key) {
            CommandAction::Passthrough => {
                let action = self.btw.handle_key(key);
                self.handle_btw_action(action);
                self.sync_btw_dropdowns();
            }
            action => self.handle_btw_palette_action(action),
        }
    }

    /// Typed or pasted text, which the popups then follow.
    pub(super) fn handle_btw_text(&mut self, text: &str, paste: bool) -> bool {
        let taken = self.btw.handle_text(text, paste);
        self.sync_btw_dropdowns();
        taken
    }

    /// A paste into `/btw`, which attaches the pictures it names, or the one
    /// on the clipboard when it is empty, as the session's composer does.
    pub(super) fn paste_into_btw(&mut self, text: &str) {
        if text.is_empty() {
            return self.paste_btw_clipboard_image();
        }
        let pictures: Vec<_> = text.lines().filter_map(try_parse_image_path).collect();
        if pictures.is_empty() {
            self.handle_btw_text(text, true);
            return;
        }
        for (path, media_type) in pictures {
            if let Some(load) = self.load_file_image(path, media_type) {
                self.queue_btw_image(load);
            }
        }
    }

    fn paste_btw_clipboard_image(&mut self) {
        if self.btw.images.is_empty()
            && let Some(load) = self.load_clipboard_image()
        {
            self.queue_btw_image(load);
        }
    }

    fn queue_btw_image(&mut self, load: ImageLoad) {
        if let Some(side) = &self.btw.side {
            self.btw.images.push((RunOwner::of(side), load));
        }
    }

    /// Attaches each picture that finished loading to the side question it
    /// was pasted into, shown or kept. One whose thread is gone is dropped.
    fn poll_btw_images(&mut self) -> Dirty {
        let mut dirty = Dirty::NO;
        let mut index = 0;
        while index < self.btw.images.len() {
            let Ok(result) = self.btw.images[index].1.try_recv() else {
                index += 1;
                continue;
            };
            let (owner, _) = self.btw.images.swap_remove(index);
            dirty = Dirty::YES;
            if let Some(image) = self.landed_image(result)
                && let Some(side) = self.btw.owner_mut(&owner)
            {
                side.window.composer_mut().attach_image(image);
            }
        }
        dirty
    }

    /// Follows the composer's line with the slash palette, and its caret
    /// with the `@` and `#` popups. A clarification has no palette: its line
    /// is about the form.
    pub(super) fn sync_btw_dropdowns(&mut self) {
        self.sync_btw_palette();
        self.sync_mention_popups();
    }

    pub(super) fn sync_btw_palette(&mut self) {
        let line = self
            .btw
            .side
            .as_ref()
            .filter(|side| side.context.is_none())
            .and_then(|side| side.window.composer())
            .map(|composer| (composer.palette_text(), composer.buffer.palette_caret()));
        match line {
            Some((line, caret)) => {
                let _ = self.btw_palette.sync(&line, caret, false);
            }
            None => self.btw_palette.close(),
        }
    }

    fn close_btw_dropdowns(&mut self) {
        self.btw_palette.close();
        self.mention_popup.close();
        self.commit_popup.close();
    }

    /// A command the palette ran goes in as the window's Enter would send
    /// it, so a line sent while an answer streams waits behind it.
    fn handle_btw_palette_action(&mut self, action: CommandAction) {
        let Some(window) = self.btw.window_mut() else {
            return;
        };
        match action {
            CommandAction::Consumed | CommandAction::Passthrough => return,
            CommandAction::Complete(completion) => window.composer_mut().complete(&completion),
            CommandAction::Run(completion) => {
                window.composer_mut().complete(&completion);
                let action = window.handle_key(KeyEvent::from(KeyCode::Enter));
                self.handle_btw_action(action);
            }
            CommandAction::Usage(usage) => return self.flash(usage),
        }
        self.sync_btw_dropdowns();
    }

    /// The window, and the popups over its composer.
    pub(super) fn view_btw(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        let ghost = self.btw_palette.ghost();
        let rect = self.btw.view(frame, area, ghost.as_deref());
        if let Some(composer) = self.btw.window().and_then(SideTranscript::composer_area) {
            if self.btw_palette.is_active() {
                self.btw_palette.view(frame, composer);
            }
            self.mention_popup.view(frame, composer);
            self.commit_popup.view(frame, composer);
        }
        rect
    }

    /// Runs a command typed in the `/btw` composer, or asks the line. A
    /// command that acts on the session says it does not run here. What the
    /// composer attached goes with whatever is asked, and back into it with
    /// the line when nothing is.
    fn submit_btw(&mut self, submission: Submission) {
        let line = submission.text.clone();
        let asked = if self.btw.is_clarifying() || !line.starts_with('/') {
            let question = aside_question(&submission, line.clone());
            self.continue_btw(line, question)
        } else {
            let command = self.btw_palette.parse(&line);
            match command.name.as_str() {
                ASIDE_NEW => {
                    self.clear_btw_thread();
                    true
                }
                ASIDE_CATCHUP => {
                    let (header, text) = catchup_question(command.args.trim());
                    let question = aside_question(&submission, text);
                    self.open_btw(
                        self.active_subagent_id().map(str::to_owned),
                        header,
                        question,
                        reads_a_prompt,
                        None,
                    )
                }
                name => {
                    if let Some(custom) = self.btw_palette.find_custom_command(name) {
                        let question = aside_question(&submission, custom.render(&command.args));
                        self.continue_btw(line, question)
                    } else if self.command_palette.resolve(name).is_some() {
                        self.flash(format!("{name}{NOT_IN_BTW}"));
                        false
                    } else {
                        let question = aside_question(&submission, line.clone());
                        self.continue_btw(line, question)
                    }
                }
            }
        };
        if !asked {
            self.restore_btw_draft(InputState::new(submission.draft, submission.images));
        }
    }

    /// Opens the long paste the composer folded, to edit it in place.
    fn open_btw_paste_editor(&mut self, id: PasteId) {
        if let Some(text) = self
            .btw
            .composer()
            .and_then(|composer| composer.paste_text(id))
        {
            let text = text.to_owned();
            self.paste_editor.open(PasteEditorTarget::Btw, id, text);
        }
    }

    fn open_btw_image(&mut self, index: usize) {
        let image = self
            .btw
            .composer()
            .and_then(|composer| composer.pending_images().get(index))
            .and_then(|source| ImageRef::from_source(source, &image_chip_label(index)));
        if let Some(image) = image {
            self.open_image_viewer(image);
        }
    }

    /// Whether the pointer was the window's or the popups' over its composer.
    pub(super) fn handle_btw_mouse(&mut self, event: MouseEvent) -> bool {
        let mention = self.mention_popup.handle_mouse(event);
        if self.handle_mention_action(mention).is_some() {
            return true;
        }
        let commit = self.commit_popup.handle_mouse(event);
        if self.handle_commit_action(commit).is_some() {
            return true;
        }
        match self.btw_palette.handle_mouse(event) {
            CommandAction::Passthrough => {}
            action => {
                self.handle_btw_palette_action(action);
                return true;
            }
        }
        let cwd = self.state.session.cwd.clone();
        let action = self.btw.handle_mouse(event, Path::new(&cwd));
        let ignored = action == SideAction::Ignored;
        self.handle_btw_action(action);
        !ignored
    }

    /// An outside click hides the window as Esc would.
    pub(super) fn dismiss_btw(&mut self) {
        Overlay::close(&mut self.btw);
        self.btw_closed();
    }

    fn handle_btw_action(&mut self, action: SideAction) {
        match action {
            SideAction::Ignored | SideAction::Consumed => {}
            SideAction::Close => self.btw_closed(),
            SideAction::Copy(text) => self.copy_to_clipboard(&text),
            SideAction::CopySelection(text) => self.copy_labelled(&text, COPIED_SELECTION),
            SideAction::Submit(submission) => self.submit_btw(submission),
            SideAction::EditPaste(id) => self.open_btw_paste_editor(id),
            SideAction::OpenImage(index) => self.open_btw_image(index),
            SideAction::Clear => self.clear_btw_thread(),
            SideAction::Interrupt => self.stop_btw_run(),
        }
    }

    /// `Ctrl+L`: forgets the thread the window shows and leaves an empty
    /// `/btw` in its place.
    pub(super) fn clear_btw_thread(&mut self) {
        let task = match &self.btw.side {
            Some(side) => side.task.clone(),
            None => self.active_subagent_id().map(str::to_owned),
        };
        let cleared = RunOwner {
            task: task.clone(),
            clarifying: false,
        };
        if self
            .btw
            .run
            .as_ref()
            .is_some_and(|run| run.owner == cleared)
        {
            self.stop_btw_run();
        }
        self.close_btw_dropdowns();
        if let Some(side) = self.btw.side.take() {
            self.unmark_btw_cutoff(side.task.as_deref());
        }
        self.btw.parked.remove(&task);
        let window = self.btw_window(TITLE, SideFooter::Ask);
        self.btw.side = Some(SideQuestion::new(task, window));
        let _ = self.refresh_btw_header();
    }

    /// Forgets every side question, for a session that is going away. What
    /// their runs spent is billed to it first, and anything a stopped run
    /// reports later never reaches the next one.
    pub(super) fn discard_btw_threads(&mut self) {
        self.stop_btw_run();
        if let Some(side) = self.btw.side.take() {
            self.unmark_btw_cutoff(side.task.as_deref());
        }
        self.btw = Btw {
            runs: self.btw.runs,
            threads: self.btw.threads,
            ..Btw::default()
        };
    }

    /// Reopens what `task`'s conversation kept, if it kept anything. A
    /// thread whose conversation has moved on says so and gets no transcript
    /// marker until its next question catches it up. One whose conversation
    /// can no longer be read stays kept, and the reason is the error.
    fn resume_btw(&mut self, task: Option<String>) -> Result<bool, String> {
        let Some(mut side) = self.btw.parked.remove(&task) else {
            return Ok(false);
        };
        let current = match &side.thread {
            None => true,
            Some(thread) => match self.btw_source(task.as_deref()) {
                Ok(source) => source.mark() == thread.mark(),
                Err(error) => {
                    self.btw.parked.insert(task, side);
                    return Err(error);
                }
            },
        };
        side.window.open();
        if side.thread.is_some() && !current {
            side.note_moved_on();
        }
        let marked = side.thread.is_some() && current;
        self.btw.side = Some(side);
        if marked {
            self.mark_btw_cutoff(task.as_deref());
        }
        Ok(true)
    }

    /// Moves the open thread onto its conversation as it stands now, if that
    /// moved on since the thread read it. False, with the reason flashed,
    /// when the conversation can no longer be read.
    fn catch_up_btw_thread(&mut self) -> bool {
        let Some(side) = &self.btw.side else {
            return true;
        };
        let Some(thread) = &side.thread else {
            return true;
        };
        let task = side.task.clone();
        let caught_up = self.btw_source(task.as_deref()).and_then(|source| {
            let mark = source.mark();
            if thread.mark() == mark {
                return Ok(None);
            }
            let prefix = self
                .btw_prompt_for(task.as_deref())
                .ok_or_else(|| PROMPT_INITIALIZING.to_owned())?;
            let fork = self.btw_fork_point(task.as_deref(), &prefix);
            Ok(Some((prefix, source.messages()?, mark, fork)))
        });
        let (prefix, base, mark, fork) = match caught_up {
            Ok(None) => return true,
            Ok(Some(caught_up)) => caught_up,
            Err(error) => {
                self.status_bar.flash(error);
                return false;
            }
        };
        if let Some(side) = self.btw.side.as_mut() {
            side.note_moved_on();
            if let Some(thread) = side.thread.as_mut() {
                thread.rebase(prefix, base, mark, fork);
            }
        }
        self.mark_btw_cutoff(task.as_deref());
        true
    }

    /// The task whose question the form shows, `None` for the main agent's.
    fn question_asker(&self) -> Option<String> {
        if self.question_form.deferred_task().is_some() {
            return None;
        }
        self.question_subagent.clone().or_else(|| {
            self.task_interactions
                .question
                .as_ref()
                .map(|origin| origin.task_id.clone())
        })
    }

    /// The prefix a side question over `task` sends, and the cache it reads,
    /// once the session can run one. A task this process ran continues its
    /// own prefix. One restored from an earlier process has none, so it
    /// borrows the main session's.
    fn btw_prompt_for(&self, task: Option<&str>) -> Option<Arc<RequestPrefix>> {
        self.task_host.as_ref()?;
        if let Some(prefix) = task.and_then(|task| {
            self.context_store
                .as_ref()?
                .request_prefix(&ContextKey::task(task))
        }) {
            return Some(prefix);
        }
        let prompt = self.btw_prompt.as_ref()?.load_full();
        (!prompt.system.is_empty()).then(|| {
            Arc::new(prompt.prefix(CacheKey::session(&SessionRef::from(self.state.session.id))))
        })
    }

    /// The conversation a side question over `task` reads: an open task's as
    /// it commits, then a finished one's as it was kept.
    fn btw_source(&self, task: Option<&str>) -> Result<BtwSource, String> {
        let Some(task) = task else {
            return Ok(match &self.shared_history {
                Some(history) => BtwSource::Live(history.load_full()),
                None => BtwSource::Kept(Arc::default()),
            });
        };
        if let Some(mirror) = self
            .context_store
            .as_ref()
            .and_then(|store| store.live_history(&ContextKey::task(task)))
        {
            return Ok(BtwSource::Live(mirror.load_full()));
        }
        self.subagent_history
            .as_ref()
            .and_then(|store| {
                let snapshot = store.snapshot();
                snapshot
                    .records()
                    .get(task)
                    .map(|record| BtwSource::Kept(Arc::clone(record.messages())))
            })
            .ok_or_else(|| TASK_HISTORY_UNAVAILABLE.to_owned())
    }

    fn capture_btw_thread(&mut self, task: Option<&str>) -> Option<BtwThread> {
        let read = self
            .btw_source(task)
            .and_then(|source| Ok((source.messages()?, source.mark())));
        let (messages, mark) = match read {
            Ok(read) => read,
            Err(error) => {
                self.status_bar.flash(error);
                return None;
            }
        };
        let Some(prefix) = self.btw_prompt_for(task) else {
            self.status_bar.flash(PROMPT_INITIALIZING.into());
            return None;
        };
        let fork = self.btw_fork_point(task, &prefix);
        self.btw.threads += 1;
        Some(BtwThread::new(
            self.btw.threads,
            prefix,
            messages,
            mark,
            fork,
        ))
    }

    /// Where a thread over `task` forks, read as the status bar reads that
    /// conversation now.
    fn btw_fork_point(&self, task: Option<&str>, prefix: &RequestPrefix) -> ForkPoint {
        let (source, context) = match task {
            None => {
                let model = self.status_main_model();
                let snapshot = self.main_context_snapshot();
                let context =
                    self.context_usage(&self.chats[0], model.as_deref(), snapshot.as_deref());
                (MAIN_SOURCE.to_owned(), Some(context))
            }
            Some(task) => match self.chat_for_task(task) {
                Some(index) => {
                    let chat = &self.chats[index];
                    let context = self.context_usage(chat, None, None);
                    (format!("{TASK_SOURCE_PREFIX}{}", chat.name), Some(context))
                }
                None => (format!("{TASK_SOURCE_PREFIX}{task}"), None),
            },
        };
        ForkPoint {
            source,
            context: context.filter(|(_, window)| *window > 0),
            model: prefix.model.id.clone(),
        }
    }

    /// Pins where the shown side question forks. Before its first question
    /// it follows the conversation as it grows; after, it names what the
    /// thread read, and says once the conversation moved past it.
    fn refresh_btw_header(&mut self) -> Dirty {
        let Some(side) = &self.btw.side else {
            return Dirty::NO;
        };
        let task = side.task.as_deref();
        let header = match &side.thread {
            Some(thread) => {
                let moved_on = thread.moved_on
                    || self
                        .btw_source(task)
                        .is_ok_and(|source| source.mark() != thread.mark());
                let state = match moved_on {
                    true => ForkState::MovedOn,
                    false => ForkState::Forked,
                };
                fork_header(&thread.fork, state)
            }
            None => match self.btw_prompt_for(task) {
                Some(prefix) => {
                    fork_header(&self.btw_fork_point(task, &prefix), ForkState::Pending)
                }
                None => vec![HEADER_INTRO.to_owned()],
            },
        };
        self.btw
            .side
            .as_mut()
            .map_or(Dirty::NO, |side| side.window.set_header(header))
    }

    /// The transcript of the conversation `task` names, while it is open.
    fn btw_chat(&mut self, task: Option<&str>) -> Option<&mut Chat> {
        let index = match task {
            None => 0,
            Some(task) => self.chat_for_task(task)?,
        };
        self.chats.get_mut(index)
    }

    fn install_btw_thread(&mut self, thread: BtwThread) {
        let Some(side) = self.btw.side.as_mut() else {
            return;
        };
        side.thread = Some(thread);
        let task = side.task.clone();
        self.mark_btw_cutoff(task.as_deref());
    }

    /// Streaming text is not in history yet and draws below every message,
    /// so a marker appended now lands exactly where the snapshot cuts.
    fn mark_btw_cutoff(&mut self, task: Option<&str>) {
        if let Some(chat) = self.btw_chat(task) {
            chat.remove_notice(BTW_CUTOFF_MARKER);
            chat.push(DisplayMessage::new(
                DisplayRole::Notice,
                BTW_CUTOFF_MARKER.into(),
            ));
        }
    }

    fn unmark_btw_cutoff(&mut self, task: Option<&str>) {
        if let Some(chat) = self.btw_chat(task) {
            chat.remove_notice(BTW_CUTOFF_MARKER);
        }
    }

    pub(crate) fn control_aside(&mut self, request: AsideRequest) {
        match request {
            AsideRequest::Start {
                task_id,
                prompt,
                controller,
                reply,
            } => {
                if controller.is_some() && self.btw_running() {
                    reply.send(Ok(AsideAdmission::Busy));
                    return;
                }
                let started = match prompt {
                    AsidePrompt::Question(question) => {
                        self.start_btw_for(task_id, question, controller)
                    }
                    AsidePrompt::CatchUp(focus) => {
                        let (header, question) = catchup_question(&focus);
                        self.open_btw(
                            task_id,
                            header,
                            AsideQuestion::text(question),
                            reads_a_prompt,
                            controller,
                        )
                    }
                };
                let admission = match self.btw.run.as_mut().filter(|_| started) {
                    Some(run) => {
                        let (sender, completion) = flume::bounded(1);
                        run.completion = Some(sender);
                        AsideAdmission::Started {
                            run_id: run.id,
                            completion,
                        }
                    }
                    None => AsideAdmission::Refused,
                };
                reply.send(Ok(admission));
            }
            AsideRequest::Stop { run_id, reply } => {
                let current = self.btw.run.as_ref().is_some_and(|run| run.id == run_id);
                if current {
                    self.stop_btw_run();
                }
                reply.send(Ok(current));
            }
        }
    }

    fn btw_running(&mut self) -> bool {
        let _ = self.poll_btw_run();
        self.btw.run.is_some()
    }

    #[cfg(test)]
    pub(crate) fn start_btw(&mut self, question: String) {
        self.start_btw_for(self.active_subagent_id().map(str::to_owned), question, None);
    }

    /// Keeps a question this screen did not get to ask in the open window's
    /// composer. An attached client's question goes back to that client.
    fn start_btw_for(
        &mut self,
        task: Option<String>,
        question: String,
        controller: Option<Controller>,
    ) -> bool {
        let local = controller.is_none();
        if !self.open_btw(
            task,
            question.clone(),
            AsideQuestion::text(question.clone()),
            |_| true,
            controller,
        ) {
            if !local {
                return false;
            }
            let draft = InputDraft {
                text: question,
                ..InputDraft::default()
            };
            self.restore_btw_draft(InputState::new(draft, Vec::new()));
            return false;
        }
        true
    }

    /// A `/btw` with a canned question, headed by a short label rather than
    /// the prompt, so the transcript does not repeat the whole prompt.
    #[cfg(test)]
    pub(crate) fn start_catchup(&mut self, focus: &str) {
        let (header, question) = catchup_question(focus);
        self.open_btw(
            self.active_subagent_id().map(str::to_owned),
            header,
            AsideQuestion::text(question),
            reads_a_prompt,
            None,
        );
    }

    /// Asks `question` in the thread the target conversation kept, caught
    /// up with it, or in a new one. `answerable` says whether the thread's
    /// view of the conversation gives the question anything to answer from.
    /// False, with the reason flashed, when it was not asked. `controller`
    /// asked it, `None` for this screen.
    fn open_btw(
        &mut self,
        task: Option<String>,
        header: String,
        question: AsideQuestion,
        answerable: fn(&BtwThread) -> bool,
        controller: Option<Controller>,
    ) -> bool {
        self.close_extract();
        self.close_btw();
        let resumed = match self.resume_btw(task.clone()) {
            Ok(resumed) => resumed,
            Err(error) => {
                self.status_bar.flash(error);
                return false;
            }
        };
        if resumed && self.btw.runs_shown() {
            self.status_bar.flash(STILL_ANSWERING.into());
            return false;
        }
        if resumed && self.btw.thread_mut().is_some() {
            if !self.catch_up_btw_thread() {
                return false;
            }
        } else {
            let Some(thread) = self.capture_btw_thread(task.as_deref()) else {
                return false;
            };
            if !resumed {
                let window = self.btw_window(TITLE, SideFooter::FollowUp);
                self.btw.side = Some(SideQuestion::new(task.clone(), window));
            }
            self.install_btw_thread(thread);
        }
        let Some(thread) = self.btw.thread_mut() else {
            return false;
        };
        if !answerable(thread) {
            self.status_bar.flash(NOTHING_TO_CATCH_UP.into());
            if !resumed {
                self.close_btw();
                self.btw.parked.remove(&task);
            }
            return false;
        }
        thread.ask(question);
        self.stream_btw_answer(header, controller);
        true
    }

    /// Asks the next question over the same thread, so it stays one cached
    /// lineage, unless the conversation moved on since, when the thread
    /// catches up with it first. False, with the reason flashed, when it was
    /// not asked.
    pub(crate) fn continue_btw(&mut self, header: String, question: AsideQuestion) -> bool {
        let _ = self.poll_btw_run();
        let Some(side) = &self.btw.side else {
            return false;
        };
        let clarifying = side.context.is_some();
        if side.thread.is_none() {
            let task = side.task.clone();
            let Some(thread) = self.capture_btw_thread(task.as_deref()) else {
                return false;
            };
            self.install_btw_thread(thread);
        } else if !clarifying && !self.catch_up_btw_thread() {
            return false;
        }
        let context = clarifying.then(|| self.question_form.clarification_context());
        let Some(thread) = self.btw.thread_mut() else {
            return false;
        };
        match context {
            Some(context) => thread.ask_clarification(question, context),
            None => thread.ask(question),
        }
        self.stream_btw_answer(header, None);
        true
    }

    /// Puts back what was not asked, in the window that shows the thread.
    fn restore_btw_draft(&mut self, draft: InputState) {
        if let Some(side) = self.btw.side.as_mut() {
            side.window.set_state(draft);
        }
        self.sync_btw_dropdowns();
    }

    /// Shows `header` as the question and starts the run that answers the
    /// thread's pending one, telling every attached client.
    fn stream_btw_answer(&mut self, header: String, controller: Option<Controller>) {
        let Some(host) = self.task_host.clone() else {
            self.flash(PROMPT_INITIALIZING.into());
            if let Some(thread) = self.btw.thread_mut() {
                thread.settle(None);
            }
            return;
        };
        self.renew_question_wait();
        self.stop_btw_run();
        let store = MediaStore::new(&self.storage);
        let btw = &mut self.btw;
        let Some(side) = btw.side.as_mut() else {
            return;
        };
        let Some(thread) = &side.thread else {
            return;
        };
        btw.runs += 1;
        let (stop, cancel) = CancelToken::new();
        let (reply_tx, reply) = flume::bounded(1);
        let asked = ask_aside(
            host,
            Arc::clone(thread.prefix()),
            thread.messages().to_vec(),
            store,
            EventSender::new(btw.sender.clone(), btw.runs),
            cancel,
            thread.asked(),
        );
        smol::spawn(async move {
            let _ = reply_tx.send(asked.await);
        })
        .detach();
        if side.context.is_none() {
            side.window.set_footer(SideFooter::FollowUp);
        }
        if let Some(controller) = &controller {
            side.window
                .push_notice(format!("{ASKED_FROM_PREFIX}{}", controller.label));
        }
        let images: Arc<[ImageSource]> = thread
            .pending_question()
            .map_or_else(Arc::default, |pending| pending.images.clone().into());
        side.window
            .chat_mut()
            .show_user_prompt(header.clone(), images);
        side.window.begin_run();
        let run = AsideRun {
            id: btw.runs,
            owner: RunOwner::of(side),
            thread: thread.id,
            controller,
            reply,
            completion: None,
            approvals: HashSet::new(),
            _stop: stop,
        };
        self.publish_aside(&run, AsideChange::Started { question: header });
        self.btw.run = Some(run);
        let _ = self.refresh_btw_header();
    }

    /// Tells every attached client of `run`'s change.
    fn publish_aside(&self, run: &AsideRun, change: AsideChange) {
        let Some(events) = &self.restore_event_tx else {
            return;
        };
        let event = AsideEvent {
            aside_id: run.id,
            thread_id: run.thread,
            task_id: run.owner.task.clone(),
            controller: run.controller.clone(),
            clarifying: run.owner.clarifying,
            change,
        };
        let _ = events.send_envelope(event.envelope());
    }

    /// The side question on the clock: a clarification whose form is gone
    /// goes with it, a finished run settles, and a window something else
    /// closed is closed properly.
    pub(super) fn tick_btw(&mut self) -> Dirty {
        if self.btw.is_clarifying() && !self.question_form.is_open() {
            self.discard_question_btw();
            return Dirty::YES;
        }
        let dirty = self.poll_btw_run() | self.poll_btw_images();
        if self
            .btw
            .side
            .as_ref()
            .is_some_and(|side| !side.window.is_open() && side.context.is_none())
        {
            self.close_btw();
            return Dirty::YES;
        }
        dirty
            | self.refresh_btw_header()
            | self
                .btw
                .side
                .as_mut()
                .map_or(Dirty::NO, |side| side.window.tick())
    }

    /// Reads what the runs reported and settles the live one if it ended.
    /// Its reply is taken before its events are read: every event a run
    /// sends goes out before its reply, so none is left behind.
    fn poll_btw_run(&mut self) -> Dirty {
        let reply = self
            .btw
            .run
            .as_ref()
            .and_then(|run| match run.reply.try_recv() {
                Ok(reply) => Some(reply),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some((Vec::new(), Err(RUN_LOST.to_owned()))),
            });
        let dirty = self.drain_btw_events();
        match reply {
            Some(reply) => {
                self.settle_btw_run(reply);
                Dirty::YES
            }
            None => dirty,
        }
    }

    fn drain_btw_events(&mut self) -> Dirty {
        let mut dirty = Dirty::NO;
        while let Ok(envelope) = self.btw.events.try_recv() {
            dirty = Dirty::YES;
            self.take_btw_event(envelope);
        }
        dirty
    }

    /// Spend is billed whichever run it came from; the rest is drawn only
    /// for the run the window shows. Approvals go to the permission prompt
    /// as a task's do, and one a stopped run leaves is taken off it.
    fn take_btw_event(&mut self, envelope: Envelope) {
        let live = self
            .btw
            .run
            .as_ref()
            .is_some_and(|run| run.id == envelope.run_id);
        match envelope.event {
            AgentEvent::ModelUsage {
                usage,
                cost,
                billing,
                provider,
                model,
                purpose,
                account,
            } => {
                if live && let Some(side) = self.btw.run_side_mut() {
                    side.window.record_request(usage, cost, billing);
                }
                self.settle_side_spend(
                    &provider,
                    account.as_deref(),
                    &model,
                    purpose,
                    usage,
                    cost,
                    billing,
                );
            }
            AgentEvent::PermissionRequestResolved { request_id, .. } if !live => {
                self.permission_prompt.resolve_pending(&request_id);
            }
            event => {
                if let Some(run) = self.btw.run.as_ref().filter(|_| live)
                    && let Some(delta) = AsideDelta::of(&event)
                {
                    self.publish_aside(run, AsideChange::Update { delta });
                }
                let Some(run) = self.btw.run.as_mut().filter(|_| live) else {
                    return;
                };
                run.track_approval(&event);
                let Some(side) = self.btw.run_side_mut() else {
                    return;
                };
                let result = side.window.handle_event(event);
                if let PermissionRouting::Taken(Some(mark)) =
                    self.route_permission(result, || Some(PERMISSION_ORIGIN.to_owned()))
                    && let Some(side) = self.btw.run_side_mut()
                {
                    mark.apply(side.window.chat_mut());
                }
            }
        }
    }

    /// Files the answer in the thread it answers. One that finished behind
    /// a closed window says so, since nothing on screen shows it.
    fn settle_btw_run(&mut self, reply: AsideReply) {
        let shown = self.btw.runs_shown();
        let Some(mut run) = self.btw.run.take() else {
            return;
        };
        let end = AsideEnd::of(&reply);
        self.publish_aside(&run, AsideChange::Ended { end });
        let (messages, done) = reply;
        if let Some(completion) = run
            .completion
            .take()
            .filter(|sender| !sender.is_disconnected())
        {
            let _ = completion.try_send((messages.clone(), done.clone()));
        }
        self.withdraw_btw_approvals(&run.owner, mem::take(&mut run.approvals));
        if !shown && !run.owner.clarifying {
            let outcome = match done {
                Ok(DoneReason::Cancelled) | Err(_) => BACKGROUND_FAILED,
                Ok(_) => BACKGROUND_ANSWERED,
            };
            self.status_bar.flash(background_flash(outcome));
        }
        let Some(side) = self.btw.owner_mut(&run.owner) else {
            return;
        };
        let answered = match done {
            Ok(DoneReason::Cancelled) => None,
            Ok(_) => Some(messages),
            Err(error) => {
                side.window
                    .chat_mut()
                    .push(DisplayMessage::new(DisplayRole::Error, error));
                None
            }
        };
        if let Some(thread) = side.thread.as_mut() {
            thread.settle(answered);
        }
        side.window.finish_run();
        if let Some(question) = side.window.take_queued().filter(|_| shown) {
            self.submit_btw(question);
        }
    }

    /// Stops the live run and says so where it was cut, unless it already
    /// finished, which settles as it would have on the next tick. Either
    /// way the question queued behind it goes back to the composer unsent.
    pub(super) fn stop_btw_run(&mut self) {
        if let Some(side) = self.btw.run_side_mut() {
            side.window.unqueue();
        }
        let _ = self.poll_btw_run();
        let Some(mut run) = self.btw.run.take() else {
            return;
        };
        self.publish_aside(
            &run,
            AsideChange::Ended {
                end: AsideEnd::cancelled(),
            },
        );
        if let Some(completion) = run.completion.take() {
            let _ = completion.try_send((Vec::new(), Ok(DoneReason::Cancelled)));
        }
        self.withdraw_btw_approvals(&run.owner, mem::take(&mut run.approvals));
        let Some(side) = self.btw.owner_mut(&run.owner) else {
            return;
        };
        if let Some(thread) = side.thread.as_mut() {
            thread.settle(None);
        }
        let chat = side.window.chat_mut();
        chat.flush();
        chat.cancel_in_progress();
        side.window.push_notice(STOPPED_NOTE);
        side.window.finish_run();
    }

    /// Takes a run's approvals off the prompt as the run goes. Stopping the
    /// run cancels each call still waiting on one, and the permission
    /// manager drops its request, so none is left for the reader to answer.
    fn withdraw_btw_approvals(&mut self, owner: &RunOwner, approvals: HashSet<String>) {
        for request_id in approvals {
            self.permission_prompt.resolve_pending(&request_id);
            if let Some(side) = self.btw.owner_mut(owner) {
                side.window.chat_mut().approval_settled(&request_id);
            }
        }
    }

    /// Whether the permission prompt draws over the open `/btw` and takes
    /// its input.
    pub(super) fn prompt_over_btw(&self) -> bool {
        self.btw.is_open() && self.permission_prompt_holds_input()
    }
}

#[cfg(test)]
const RUN_DEADLINE: Duration = Duration::from_secs(30);
#[cfg(test)]
const NO_RUN: &str = "a side question must be running";
#[cfg(test)]
const RUN_HUNG: &str = "the side question never finished";
#[cfg(test)]
const NEVER_ASKED: &str = "the side question never asked for an approval";
#[cfg(test)]
const NEVER_SETTLED: &str = "the side question never let go of its approval";
#[cfg(test)]
const IMAGE_NEVER_LOADED: &str = "a picture pasted into /btw never loaded";

#[cfg(test)]
impl App {
    /// Waits for the live run to end, then settles it as a tick would.
    pub(super) fn await_btw_run(&mut self) {
        self.await_btw_reply();
        let _ = self.poll_btw_run();
    }

    /// Waits for every picture pasted into a side question to load, then
    /// attaches it as the tick would.
    pub(super) fn settle_btw_images(&mut self) {
        for (_, load) in &mut self.btw.images {
            let (sender, landed) = flume::bounded(1);
            let loaded = load.recv_timeout(RUN_DEADLINE).expect(IMAGE_NEVER_LOADED);
            sender.send(loaded).unwrap();
            *load = landed;
        }
        let _ = self.poll_btw_images();
    }

    /// Shows what the runs report until the prompt holds an approval.
    pub(super) fn await_btw_approval(&mut self) {
        let deadline = std::time::Instant::now() + RUN_DEADLINE;
        while !self.permission_prompt.is_open() {
            let envelope = self.btw.events.recv_deadline(deadline).expect(NEVER_ASKED);
            self.take_btw_event(envelope);
        }
    }

    /// Waits for a run to report the approval `request_id` gone, as one
    /// does once it is answered or its call is cancelled.
    pub(super) fn await_btw_approval_gone(&self, request_id: &str) {
        let deadline = std::time::Instant::now() + RUN_DEADLINE;
        loop {
            let envelope = self
                .btw
                .events
                .recv_deadline(deadline)
                .expect(NEVER_SETTLED);
            if matches!(
                &envelope.event,
                AgentEvent::PermissionRequestResolved { request_id: gone, .. } if gone == request_id
            ) {
                return;
            }
        }
    }

    /// Waits for the live run to end and leaves it for the next poll, as a
    /// run that finished between two ticks is.
    pub(super) fn await_btw_reply(&mut self) {
        let run = self.btw.run.as_mut().expect(NO_RUN);
        let reply = run.reply.recv_timeout(RUN_DEADLINE).expect(RUN_HUNG);
        let (finished, held) = flume::bounded(1);
        let _ = finished.send(reply);
        run.reply = held;
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use caudra_providers::{ContentBlock, DOCUMENT_OMITTED_PREFIX, DocumentSource, RequestOptions};
    use caudra_storage::StateDir;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::app::tests::{BtwScript, btw_host, btw_reply, gated_provider};
    use crate::components::test_model;

    const Q: &str = "why sqlite?";
    const ANSWER: &str = "it ships in the binary";
    const BASE: &str = "let's pick a database";
    const SYSTEM: &str = "system";
    const TOOL: &str = "file_read";
    const PDF_CALL: &str = "fetch-pdf";
    const PDF_URL: &str = "https://example.com/paper.pdf";
    const PDF_DATA: &str = "JVBERi0xLjc=";
    const CONTEXT_USED: u32 = 143_500;
    const CONTEXT_WINDOW: u32 = 372_000;

    fn fork(context: Option<(u32, u32)>) -> ForkPoint {
        ForkPoint {
            source: MAIN_SOURCE.to_owned(),
            context,
            model: test_model().id,
        }
    }

    #[test_case(ForkState::Pending, PENDING_PREFIX, false ; "pending")]
    #[test_case(ForkState::Forked, FORKED_PREFIX, false ; "forked")]
    #[test_case(ForkState::MovedOn, FORKED_PREFIX, true ; "moved_on")]
    fn the_header_says_where_the_thread_forks(state: ForkState, opens: &str, moved_on: bool) {
        let header = fork_header(&fork(Some((CONTEXT_USED, CONTEXT_WINDOW))), state);
        assert_eq!(header[0], HEADER_INTRO);
        let row = &header[1];
        assert!(row.starts_with(opens), "{row}");
        for part in [
            format!(
                "{}/{}",
                format_tokens(CONTEXT_USED),
                format_tokens(CONTEXT_WINDOW)
            ),
            format!("({}%)", context_share(CONTEXT_USED, CONTEXT_WINDOW)),
            test_model().id,
        ] {
            assert!(row.contains(&part), "{row} must name {part}");
        }
        assert_eq!(row.ends_with(MOVED_ON_SUFFIX), moved_on, "{row}");
    }

    #[test]
    fn an_unmeasured_conversation_leaves_the_context_out() {
        let header = fork_header(&fork(None), ForkState::Forked);
        assert_eq!(
            header[1],
            format!(
                "{FORKED_PREFIX}{MAIN_SOURCE}{HEADER_SEPARATOR}{}",
                test_model().id
            )
        );
    }

    fn assistant(content: Vec<ContentBlock>) -> Message {
        Message {
            role: Role::Assistant,
            content,
            ..Default::default()
        }
    }

    /// A resumed session holds only a reference to a PDF. The run loads it
    /// before it sends, so the PDF goes out attached while its file exists,
    /// and as a note to fetch it again only once the file is gone.
    #[test_case(true ; "stored_file_attaches")]
    #[test_case(false ; "missing_file_becomes_a_note")]
    fn a_restored_pdf_is_loaded_before_the_side_question_sends(file_exists: bool) {
        let temp = TempDir::new().unwrap();
        let store = MediaStore::new(&StateDir::from_path(temp.path().to_path_buf()));
        let mut document = DocumentSource {
            url: PDF_URL.into(),
            filename: None,
            page_count: 1,
            stored: None,
            data: Some(Arc::from(PDF_DATA)),
        };
        document.store_in(&store).unwrap();
        document.data = None;
        if !file_exists {
            fs::remove_file(store.path(&document.stored.as_ref().unwrap().sha256)).unwrap();
        }
        let mut result = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: PDF_CALL.into(),
                content: ANSWER.into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        };
        result
            .tool_result_documents
            .insert(PDF_CALL.into(), vec![document]);
        let messages = vec![
            Message::user(BASE.into()),
            assistant(vec![ContentBlock::tool_use(PDF_CALL, TOOL, json!({}))]),
            result,
        ];
        let (
            provider,
            BtwScript {
                responses,
                requests,
            },
        ) = gated_provider();
        let mut model = test_model();
        model.supports_pdf = true;
        let prefix = Arc::new(RequestPrefix {
            provider,
            model,
            system: SYSTEM.into(),
            tools: json!([]),
            opts: RequestOptions::default(),
            cache_key: None,
        });
        responses.send(btw_reply(ANSWER)).unwrap();
        let (events, _received) = flume::unbounded();
        let (_stop, cancel) = CancelToken::new();

        let (_, done) = smol::block_on(ask_aside(
            btw_host(),
            prefix,
            messages,
            store,
            EventSender::new(events, 0),
            cancel,
            AsideQuestion::text(Q),
        ));

        assert_eq!(done, Ok(DoneReason::EndTurn));
        let sent = requests.try_recv().unwrap().messages;
        let attached: Vec<_> = sent
            .iter()
            .flat_map(Message::result_documents)
            .map(|document| document.data.as_deref())
            .collect();
        let noted = sent.iter().any(|message| {
            message.content.iter().any(|block| {
                matches!(block, ContentBlock::ToolResult { content, .. }
                    if content.contains(DOCUMENT_OMITTED_PREFIX))
            })
        });
        if file_exists {
            assert_eq!(attached, [Some(PDF_DATA)]);
        } else {
            assert!(attached.is_empty());
        }
        assert_eq!(noted, !file_exists);
    }
}
