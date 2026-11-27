//! Which notes a dream rereads, chosen without a model: notes a learner run
//! found contradicted, clusters of near-duplicates, notes whose anchors fail
//! a cheap check, volatile notes nobody confirmed for a month, notes recalled
//! often and never read, and notes written since dreaming began that no dream
//! reread yet, beside the older notes nearest them. A note a dream reread
//! rests two weeks unless it changes or is contradicted. An empty worklist
//! means no dream runs.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;

use caudra_storage::memory_journal::{Access, Entry, EntryOrigin, body_hash};
use serde::Serialize;

use super::anchors::{Anchors, code_facts, volatile};
use super::{Place, ShownNote};
use crate::memory::search::{name_words, significant_words, stems};
use crate::memory::store::{MemoryError, MemoryStore};

/// Notes one dream rereads, cluster mates and neighbours included.
pub const MAX_NOTES: usize = 6;
/// Most notes of one duplicate cluster a dream rereads.
const MAX_CLUSTER: usize = 3;
/// Older notes shown beside a new one.
const NEIGHBOURS: usize = 2;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// How long a volatile note goes unconfirmed before a dream rereads it.
const VOLATILE_AFTER_MS: i64 = 30 * DAY_MS;
/// How long a note a dream reread waits before one rereads it again, unless
/// it changed or was contradicted.
const REST_MS: i64 = 14 * DAY_MS;
/// Recalls without a read that make a note worth a second look.
const RECALLED_OFTEN: u64 = 5;
/// How much of two notes' titles must match for them to look like one.
const TITLE_OVERLAP: f64 = 0.4;
/// How much of two notes' bodies must match on top of their titles.
const BODY_OVERLAP: f64 = 0.25;
const NAME_WEIGHT: usize = 4;

/// Why a note is on the worklist, most pressing first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Contradicted,
    Duplicate,
    FailedCheck,
    Volatile,
    RecalledUnread,
    New,
}

impl Source {
    pub const ALL: [Self; 6] = [
        Self::Contradicted,
        Self::Duplicate,
        Self::FailedCheck,
        Self::Volatile,
        Self::RecalledUnread,
        Self::New,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Contradicted => "contradicted",
            Self::Duplicate => "duplicate",
            Self::FailedCheck => "failed_check",
            Self::Volatile => "volatile",
            Self::RecalledUnread => "recalled_unread",
            Self::New => "new",
        }
    }
}

/// A live note with what the journal knows of its use.
#[derive(Debug, Clone)]
pub struct Note {
    pub place: Place,
    pub entry: Entry,
    pub access: Access,
    pub cues: Vec<String>,
    /// When a dream last reread this version of it.
    pub dreamed_ms: Option<i64>,
}

impl Note {
    pub fn address(&self) -> String {
        self.place.address(&self.entry.meta.name)
    }

    pub fn shown(&self, failed_check: bool) -> ShownNote {
        ShownNote {
            failed_check,
            ..ShownNote::new(
                self.place.clone(),
                self.entry.meta.name.clone(),
                self.entry.body.clone(),
                self.cues.clone(),
            )
        }
    }
}

/// A note worth rereading, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Candidate {
    pub address: String,
    pub source: Source,
    /// What the source found, for the dreamer to read.
    pub detail: String,
    /// Notes shown with it: its cluster, or the older notes nearest it.
    pub beside: Vec<String>,
    /// Of a duplicate cluster, whether a quick judgement found each note
    /// beside it a duplicate of it or superseding it.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub judged: BTreeMap<String, bool>,
}

pub struct Inputs<'a> {
    pub notes: &'a [Note],
    /// Addresses a learner run or the pre-screen found contradicted, with why.
    pub contradicted: &'a HashMap<String, String>,
    /// Addresses another dream holds.
    pub held: &'a HashSet<String>,
    /// When the project's first dream started: a note written since that no
    /// dream reread in its version is new, however many dreams passed it by.
    pub new_since: Option<i64>,
    pub now_ms: i64,
    pub anchors: Option<&'a Anchors<'a>>,
}

/// Every note worth rereading under its most pressing source, but one a
/// dream reread in this version within [`REST_MS`] unless contradicted.
/// Contradicted notes come first, then the other sources take turns, oldest
/// first within each, the source that leads changing each day.
pub fn candidates(inputs: &Inputs<'_>) -> Vec<Candidate> {
    let words: Vec<Words> = inputs.notes.iter().map(Words::of).collect();
    let mut found: Vec<(Source, i64, Candidate)> = Vec::new();
    let mut listed: HashSet<String> = HashSet::new();
    let mut add = |source: Source, note: &Note, detail: String, beside: Vec<String>| {
        let address = note.address();
        let resting = source != Source::Contradicted
            && note
                .dreamed_ms
                .is_some_and(|dreamed| inputs.now_ms - dreamed < REST_MS);
        if !resting && listed.insert(address.clone()) {
            found.push((
                source,
                note.entry.meta.created_ms,
                Candidate {
                    address,
                    source,
                    detail,
                    beside,
                    judged: BTreeMap::new(),
                },
            ));
        }
    };
    for note in inputs.notes {
        if let Some(reason) = inputs.contradicted.get(&note.address()) {
            add(Source::Contradicted, note, reason.clone(), Vec::new());
        }
    }
    for cluster in clusters(inputs.notes, &words) {
        let Some((first, rest)) = cluster.split_first() else {
            continue;
        };
        let beside = rest
            .iter()
            .map(|index| inputs.notes[*index].address())
            .collect();
        add(
            Source::Duplicate,
            &inputs.notes[*first],
            String::new(),
            beside,
        );
    }
    for note in inputs.notes {
        if let Some(failed) = inputs
            .anchors
            .and_then(|anchors| anchors.failed(&note.entry.body))
        {
            add(Source::FailedCheck, note, failed, Vec::new());
        }
    }
    for note in inputs.notes {
        let verified = note
            .access
            .last_verified_ms
            .unwrap_or(note.entry.meta.created_ms);
        if inputs.now_ms - verified > VOLATILE_AFTER_MS && volatile(&note.entry.body) {
            add(Source::Volatile, note, String::new(), Vec::new());
        }
    }
    for note in inputs.notes {
        if note.access.recalled >= RECALLED_OFTEN && note.access.read == 0 {
            add(Source::RecalledUnread, note, String::new(), Vec::new());
        }
    }
    if let Some(since) = inputs.new_since {
        for (index, note) in inputs.notes.iter().enumerate() {
            if note.entry.meta.created_ms > since
                && note.dreamed_ms.is_none()
                && !matches!(
                    note.entry.meta.origin,
                    EntryOrigin::Dream(_) | EntryOrigin::Revert(_)
                )
            {
                let beside = nearest_older(inputs.notes, &words, index);
                add(Source::New, note, String::new(), beside);
            }
        }
    }
    found.sort_by(|(a_source, a_created, a), (b_source, b_created, b)| {
        (a_source, a_created, &a.address).cmp(&(b_source, b_created, &b.address))
    });
    let mut queues: Vec<VecDeque<Candidate>> =
        Source::ALL.iter().map(|_| VecDeque::new()).collect();
    for (source, _, candidate) in found {
        queues[source as usize].push_back(candidate);
    }
    let mut ordered: Vec<Candidate> = queues[Source::Contradicted as usize].drain(..).collect();
    let mut rest = queues.split_off(Source::Contradicted as usize + 1);
    let leading = usize::try_from(inputs.now_ms / DAY_MS).unwrap_or_default() % rest.len();
    rest.rotate_left(leading);
    while rest.iter().any(|queue| !queue.is_empty()) {
        ordered.extend(rest.iter_mut().filter_map(VecDeque::pop_front));
    }
    ordered
}

/// Adds to the finding of each picked note whose check failed what the files
/// git tracks in `root` say of the code it names, from its body in `bodies`
/// by address.
pub fn add_code_facts(picked: &mut [Candidate], bodies: &HashMap<String, String>, root: &Path) {
    for candidate in picked
        .iter_mut()
        .filter(|candidate| candidate.source == Source::FailedCheck)
    {
        let Some(body) = bodies.get(&candidate.address) else {
            continue;
        };
        for fact in code_facts(root, body) {
            candidate.detail.push('\n');
            candidate.detail.push_str(&fact);
        }
    }
}

/// The live notes of every place, with their access counts and cue words.
pub fn notes(places: &[(Place, Arc<MemoryStore>)]) -> Result<Vec<Note>, MemoryError> {
    let mut notes = Vec::new();
    for (place, store) in places {
        store.reconcile()?;
        let mut accesses = store.accesses()?;
        let mut cues = store.cues()?;
        let mut dreamed = store.journal().dreamed(store.scope())?;
        notes.extend(store.current()?.into_iter().map(|entry| {
            Note {
                place: place.clone(),
                access: accesses.remove(&entry.meta.name).unwrap_or_default(),
                cues: cues.remove(&entry.meta.name).unwrap_or_default(),
                dreamed_ms: dreamed
                    .remove(&entry.meta.name)
                    .filter(|(hash, _)| *hash == body_hash(&entry.body))
                    .map(|(_, dreamed_ms)| dreamed_ms),
                entry,
            }
        }));
    }
    Ok(notes)
}

/// The candidates one dream takes, at most [`MAX_NOTES`] notes in all, none
/// another dream holds and none twice.
pub fn pick(candidates: &[Candidate], held: &HashSet<String>) -> Vec<Candidate> {
    let mut taken: HashSet<&str> = HashSet::new();
    let mut picked = Vec::new();
    for candidate in candidates {
        if taken.len() >= MAX_NOTES {
            break;
        }
        if held.contains(&candidate.address) || taken.contains(candidate.address.as_str()) {
            continue;
        }
        let beside: Vec<String> = candidate
            .beside
            .iter()
            .filter(|address| !held.contains(*address) && !taken.contains(address.as_str()))
            .cloned()
            .collect();
        if candidate.source == Source::Duplicate && beside.is_empty() {
            continue;
        }
        if !picked.is_empty() && taken.len() + 1 + beside.len() > MAX_NOTES {
            continue;
        }
        taken.insert(&candidate.address);
        taken.extend(
            candidate
                .beside
                .iter()
                .filter(|address| beside.contains(address))
                .map(String::as_str),
        );
        picked.push(Candidate {
            beside,
            ..candidate.clone()
        });
    }
    picked
}

/// A note's title stems (name and heading) and body stems.
struct Words {
    title: BTreeSet<String>,
    body: BTreeSet<String>,
}

impl Words {
    fn of(note: &Note) -> Self {
        let mut title = name_words(&note.entry.meta.name);
        title.extend(significant_words(&note.entry.meta.heading));
        Self {
            title: stems(&title),
            body: stems(&significant_words(&note.entry.body)),
        }
    }

    fn overlaps(&self, other: &Self) -> bool {
        jaccard(&self.title, &other.title) >= TITLE_OVERLAP
            && jaccard(&self.body, &other.body) >= BODY_OVERLAP
    }

    fn shared(&self, other: &Self) -> usize {
        NAME_WEIGHT * self.title.intersection(&other.title).count()
            + self.body.intersection(&other.body).count()
    }
}

fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    let union = a.union(b).count();
    match union {
        0 => 0.0,
        _ => a.intersection(b).count() as f64 / union as f64,
    }
}

/// Groups of notes in one place whose titles and bodies overlap, each at
/// most [`MAX_CLUSTER`] notes, oldest first. Only notes sharing a title
/// stem are compared.
fn clusters(notes: &[Note], words: &[Words]) -> Vec<Vec<usize>> {
    let mut by_stem: HashMap<(&Place, &str), Vec<usize>> = HashMap::new();
    for (index, (note, words)) in notes.iter().zip(words).enumerate() {
        for stem in &words.title {
            by_stem.entry((&note.place, stem)).or_default().push(index);
        }
    }
    let mut parent: Vec<usize> = (0..notes.len()).collect();
    let mut compared: HashSet<(usize, usize)> = HashSet::new();
    for indexes in by_stem.values() {
        for (position, &a) in indexes.iter().enumerate() {
            for &b in &indexes[position + 1..] {
                if compared.insert((a, b)) && words[a].overlaps(&words[b]) {
                    let (root_a, root_b) = (root(&mut parent, a), root(&mut parent, b));
                    parent[root_a.max(root_b)] = root_a.min(root_b);
                }
            }
        }
    }
    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for index in 0..notes.len() {
        let root = root(&mut parent, index);
        groups.entry(root).or_default().push(index);
    }
    let mut clusters: Vec<Vec<usize>> = groups
        .into_values()
        .filter(|group| group.len() > 1)
        .map(|mut group| {
            group.sort_by_key(|index| (notes[*index].entry.meta.created_ms, *index));
            group.truncate(MAX_CLUSTER);
            group
        })
        .collect();
    clusters.sort();
    clusters
}

fn root(parent: &mut [usize], mut index: usize) -> usize {
    while parent[index] != index {
        parent[index] = parent[parent[index]];
        index = parent[index];
    }
    index
}

/// The older notes in the same place sharing the most words with note
/// `index`, at most [`NEIGHBOURS`].
fn nearest_older(notes: &[Note], words: &[Words], index: usize) -> Vec<String> {
    let note = &notes[index];
    let mut scored: Vec<(usize, i64, String)> = notes
        .iter()
        .zip(words)
        .filter(|(other, _)| {
            other.place == note.place && other.entry.meta.created_ms < note.entry.meta.created_ms
        })
        .map(|(other, other_words)| {
            (
                words[index].shared(other_words),
                other.entry.meta.created_ms,
                other.address(),
            )
        })
        .filter(|(shared, _, _)| *shared > 0)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
    scored
        .into_iter()
        .take(NEIGHBOURS)
        .map(|(_, _, address)| address)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Instant;
    use std::{env, fs, iter};

    use caudra_storage::StateDir;
    use caudra_storage::memory_journal::{EntryKind, EntryMeta, Provenance};
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::memory::store::{Source as NoteFiles, now_ms};

    const NOW_MS: i64 = 400 * DAY_MS;
    const OLD_MS: i64 = 100 * DAY_MS;
    const DREAMS_BEGAN_MS: i64 = 390 * DAY_MS;
    const FRESH_MS: i64 = 395 * DAY_MS;
    const DRY_RUN_NOTES: &str = "DREAM_DRY_RUN_NOTES";
    const DRY_RUN_CREATED: &str = "DREAM_DRY_RUN_CREATED";
    const DRY_RUN_REPO: &str = "DREAM_DRY_RUN_REPO";
    const DRY_RUN_SCOPE: &str = "dry-run";
    const SIMULATED_DAYS: i64 = 30;
    const VOLATILE_NOTES: i64 = 20;
    const FIRST_HASH: i64 = 0xabc_1230;

    fn note(name: &str, heading: &str, body: &str, created_ms: i64) -> Note {
        Note {
            place: Place::Project,
            entry: Entry {
                meta: EntryMeta {
                    seq: 0,
                    kind: EntryKind::Note,
                    name: name.to_owned(),
                    heading: heading.to_owned(),
                    body_bytes: 0,
                    origin: EntryOrigin::External,
                    created_ms,
                    forgotten: false,
                    provenance: Provenance::default(),
                },
                body: body.to_owned(),
            },
            access: Access::default(),
            cues: Vec::new(),
            dreamed_ms: None,
        }
    }

    fn store() -> Vec<Note> {
        let mut recalled = note(
            "ports.md",
            "Ports",
            "The dev server listens on 4000.",
            OLD_MS,
        );
        recalled.access.recalled = RECALLED_OFTEN;
        vec![
            note(
                "release.md",
                "Release",
                "Bump the version, tag it, publish the crate.",
                OLD_MS,
            ),
            note(
                "releases.md",
                "Releases",
                "Bump the version, then tag and publish the crate.",
                OLD_MS + 1,
            ),
            note(
                "wip.md",
                "Work in progress",
                "Commit 1a2b3c4 is unpushed.",
                OLD_MS,
            ),
            recalled,
            note("shell.md", "Shell", "The user runs fish.", FRESH_MS),
            note(
                "fish.md",
                "Fish shell",
                "Completions live in the config directory.",
                OLD_MS,
            ),
        ]
    }

    fn sources(notes: &[Note], contradicted: &HashMap<String, String>) -> Vec<(String, Source)> {
        let inputs = Inputs {
            notes,
            contradicted,
            held: &HashSet::new(),
            new_since: Some(DREAMS_BEGAN_MS),
            now_ms: NOW_MS,
            anchors: None,
        };
        candidates(&inputs)
            .into_iter()
            .map(|candidate| (candidate.address, candidate.source))
            .collect()
    }

    #[test]
    fn each_source_finds_its_notes_in_order() {
        let notes = store();
        let contradicted = HashMap::from([("ports.md".to_owned(), "moved to 5000".to_owned())]);

        assert_eq!(
            sources(&notes, &contradicted),
            [
                ("ports.md".to_owned(), Source::Contradicted),
                ("release.md".to_owned(), Source::Duplicate),
                ("wip.md".to_owned(), Source::Volatile),
                ("shell.md".to_owned(), Source::New),
            ]
        );
    }

    #[test]
    fn a_new_note_comes_with_its_nearest_older_note() {
        let notes = store();
        let inputs = Inputs {
            notes: &notes,
            contradicted: &HashMap::new(),
            held: &HashSet::new(),
            new_since: Some(DREAMS_BEGAN_MS),
            now_ms: NOW_MS,
            anchors: None,
        };

        let new = candidates(&inputs)
            .into_iter()
            .find(|candidate| candidate.source == Source::New)
            .unwrap();

        assert_eq!(new.beside[0], "fish.md");
    }

    #[test_case(&[], 4 ; "everything_free")]
    #[test_case(&["releases.md"], 3 ; "a_held_cluster_mate_leaves_no_cluster")]
    fn pick_skips_what_another_dream_holds(held: &[&str], picked: usize) {
        let notes = store();
        let held: HashSet<String> = held.iter().map(|name| (*name).to_owned()).collect();
        let inputs = Inputs {
            notes: &notes,
            contradicted: &HashMap::new(),
            held: &held,
            new_since: Some(DREAMS_BEGAN_MS),
            now_ms: NOW_MS,
            anchors: None,
        };

        let picks = pick(&candidates(&inputs), &held);

        assert_eq!(picks.len(), picked, "{picks:?}");
        let addresses: Vec<&String> = picks
            .iter()
            .flat_map(|pick| iter::once(&pick.address).chain(&pick.beside))
            .collect();
        assert!(addresses.len() <= MAX_NOTES);
        assert!(addresses.iter().all(|address| !held.contains(*address)));
    }

    /// Computes the worklist of a copy of real notes and prints what each
    /// source found: `DREAM_DRY_RUN_NOTES` names the copied notes directory,
    /// `DREAM_DRY_RUN_CREATED` a JSON object of each note's creation time,
    /// and `DREAM_DRY_RUN_REPO` the repository the anchors are checked in.
    #[test]
    #[ignore = "reads a copy of real notes named by the environment"]
    fn dry_run_on_copied_notes() {
        let variable = |name: &str| env::var(name).unwrap_or_else(|_| panic!("set {name}"));
        let notes_dir = PathBuf::from(variable(DRY_RUN_NOTES));
        let created: HashMap<String, i64> =
            serde_json::from_str(&fs::read_to_string(variable(DRY_RUN_CREATED)).unwrap()).unwrap();
        let repo = PathBuf::from(variable(DRY_RUN_REPO));
        let state = TempDir::new().unwrap();
        let store = MemoryStore::open(
            &StateDir::from_path(state.path().to_path_buf()),
            DRY_RUN_SCOPE.to_owned(),
            NoteFiles::Local(notes_dir),
        )
        .unwrap();
        let started = Instant::now();
        let mut notes = super::notes(&[(Place::Project, Arc::new(store))]).unwrap();
        for note in &mut notes {
            if let Some(created_ms) = created.get(&note.entry.meta.name) {
                note.entry.meta.created_ms = *created_ms;
            }
        }
        let anchors = Anchors::new(&repo);
        let inputs = Inputs {
            notes: &notes,
            contradicted: &HashMap::new(),
            held: &HashSet::new(),
            new_since: None,
            now_ms: now_ms(),
            anchors: Some(&anchors),
        };
        let found = candidates(&inputs);
        let picked = pick(&found, &HashSet::new());
        let counts: Vec<(&str, usize)> = Source::ALL
            .iter()
            .map(|source| {
                let count = found.iter().filter(|found| found.source == *source).count();
                (source.as_str(), count)
            })
            .collect();
        let report = json!({
            "notes": notes.len(),
            "candidates": found.len(),
            "by_source": counts,
            "elapsed_ms": started.elapsed().as_millis(),
            "picked": picked,
            "candidates_list": found,
        });
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
    }

    /// One dream a day over [`SIMULATED_DAYS`], each marking what it reread.
    /// Returns the days each note was picked on.
    fn dream_daily(
        notes: &mut [Note],
        contradicted: &HashMap<String, String>,
    ) -> HashMap<String, Vec<i64>> {
        let mut picked_on: HashMap<String, Vec<i64>> = HashMap::new();
        for day in 0..SIMULATED_DAYS {
            let now_ms = NOW_MS + day * DAY_MS;
            let inputs = Inputs {
                notes,
                contradicted,
                held: &HashSet::new(),
                new_since: Some(DREAMS_BEGAN_MS),
                now_ms,
                anchors: None,
            };
            let reread: HashSet<String> = pick(&candidates(&inputs), &HashSet::new())
                .into_iter()
                .flat_map(|pick| iter::once(pick.address).chain(pick.beside))
                .collect();
            for note in notes
                .iter_mut()
                .filter(|note| reread.contains(&note.address()))
            {
                note.dreamed_ms = Some(now_ms);
                picked_on.entry(note.address()).or_default().push(day);
            }
        }
        picked_on
    }

    #[test]
    fn every_due_note_gets_a_turn_and_then_rests() {
        let mut notes = store();
        notes.extend((0..VOLATILE_NOTES).map(|index| {
            note(
                &format!("deploy{index}.md"),
                &format!("Deploy{index}"),
                &format!("Commit {:07x} is unpushed.", FIRST_HASH + index),
                OLD_MS,
            )
        }));
        let due: Vec<String> = sources(&notes, &HashMap::new())
            .into_iter()
            .map(|(address, _)| address)
            .collect();

        let picked_on = dream_daily(&mut notes, &HashMap::new());

        for address in &due {
            let days = picked_on
                .get(address)
                .unwrap_or_else(|| panic!("{address} starved"));
            assert!(
                days[0] < REST_MS / DAY_MS,
                "{address} waited until day {}",
                days[0]
            );
            assert!(
                days.windows(2)
                    .all(|pair| pair[1] - pair[0] >= REST_MS / DAY_MS),
                "{address} reread on days {days:?}"
            );
        }
    }

    #[test]
    fn a_contradicted_note_never_rests() {
        let mut notes = store();
        let contradicted = HashMap::from([("ports.md".to_owned(), "moved to 5000".to_owned())]);

        let picked_on = dream_daily(&mut notes, &contradicted);

        assert_eq!(picked_on["ports.md"].len(), SIMULATED_DAYS as usize);
    }

    /// However many dreams pass a new note by, it stays new until one
    /// rereads it.
    #[test_case(None => true ; "no_dream_reread_it")]
    #[test_case(Some(NOW_MS) => false ; "a_dream_reread_it")]
    fn a_new_note_stays_new_until_a_dream_rereads_it(dreamed_ms: Option<i64>) -> bool {
        let mut fresh = note("shell.md", "Shell", "The user runs fish.", FRESH_MS);
        fresh.dreamed_ms = dreamed_ms;
        let notes = [fresh];
        let inputs = Inputs {
            notes: &notes,
            contradicted: &HashMap::new(),
            held: &HashSet::new(),
            new_since: Some(DREAMS_BEGAN_MS),
            now_ms: NOW_MS + REST_MS + SIMULATED_DAYS * DAY_MS,
            anchors: None,
        };

        candidates(&inputs)
            .iter()
            .any(|candidate| candidate.source == Source::New)
    }

    #[test]
    fn a_quiet_store_has_an_empty_worklist() {
        let notes = vec![note("shell.md", "Shell", "The user runs fish.", OLD_MS)];

        assert!(sources(&notes, &HashMap::new()).is_empty());
    }
}
