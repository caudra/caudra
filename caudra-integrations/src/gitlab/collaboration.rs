//! Merge requests, edited and triaged: the title and description, the
//! viewer's own notes, award emoji, reviewers and labels. A note is read
//! through its merge request first, so an id from elsewhere is never
//! touched.

use serde::Serialize;
use serde::de::IgnoredAny;

use super::GitLab;
use super::api::{Api, refusal};
use super::merge_requests::{
    AWARD_EMOJI, MERGE_REQUESTS, NOTES, PAGE_SIZE, PAGE_SIZE_TEXT, PER_PAGE, PROJECTS, SEARCH,
    fresh_merge_request, merge_request, own_comment,
};
use super::review::BodyOnly;
use super::wire::{Award, Note, ProjectLabel, User, drafted, reaction_name, undrafted};
use crate::IntegrationError;
use crate::change_requests::{ChangeRequestEditing, ChangeRequestTriage};
use crate::connection::Connection;
use crate::model::{
    ChangeRequestEdit, ChangeRequestRef, Comment, Label, LabelChange, Listing, Participant,
    ReactionChange, RepoRef, ReviewerChange,
};
use crate::transport::Method;

pub(super) const USERS: &str = "users";
const LABELS: &str = "labels";
const LABEL_SEPARATOR: &str = ",";
const LABEL_SEPARATOR_CHAR: char = ',';
/// What GitLab takes for "no reviewers" in place of an empty list.
const NO_REVIEWERS: u64 = 0;
const NOT_FOUND: u16 = 404;
pub(super) const NOT_ON_MERGE_REQUEST: &str = "is not on this merge request";
pub(super) const NOT_OWN: &str = "Only your own comments can be changed";
pub(super) const NO_TEAMS: &str = "GitLab asks people to review, not teams";
pub(super) const NOT_A_MEMBER: &str = "is not a member of this project";
pub(super) const COMMA_IN_LABEL: &str = "A label name cannot contain a comma here";

#[derive(Serialize)]
struct EditBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
}

#[derive(Serialize)]
struct AwardBody {
    name: &'static str,
}

#[derive(Serialize)]
struct ReviewersBody {
    reviewer_ids: Vec<u64>,
}

#[derive(Serialize)]
struct LabelsBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    add_labels: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remove_labels: Option<String>,
}

impl ChangeRequestEditing for GitLab {
    /// A new title keeps the draft marker the merge request has.
    fn edit(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        edit: &ChangeRequestEdit,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let title = match &edit.title {
            Some(title) if fresh_merge_request(&api, change)?.is_draft() => Some(drafted(title)),
            Some(title) => Some(undrafted(title).to_owned()),
            None => None,
        };
        let iid = change.number.to_string();
        let _: IgnoredAny = api.send_json(
            Method::Put,
            &[PROJECTS, change.repo.as_str(), MERGE_REQUESTS, &iid],
            &EditBody {
                title: title.as_deref(),
                description: edit.body.as_deref(),
            },
        )?;
        Ok(())
    }

    fn edit_comment(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        comment: &str,
        body: &str,
    ) -> Result<Comment, IntegrationError> {
        let api = Api::new(connection)?;
        own_note(&api, change, comment)?;
        let iid = change.number.to_string();
        let note: Note = api.send_json(
            Method::Put,
            &[
                PROJECTS,
                change.repo.as_str(),
                MERGE_REQUESTS,
                &iid,
                NOTES,
                comment,
            ],
            &BodyOnly { body },
        )?;
        Ok(own_comment(connection, change, note))
    }

    fn delete_comment(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        comment: &str,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        own_note(&api, change, comment)?;
        let iid = change.number.to_string();
        let response = api.delete(&[
            PROJECTS,
            change.repo.as_str(),
            MERGE_REQUESTS,
            &iid,
            NOTES,
            comment,
        ])?;
        if response.is_success() {
            connection.forget_answers();
            Ok(())
        } else {
            Err(refusal(&response))
        }
    }

    /// Awards an emoji once, and takes back only the viewer's own.
    fn react(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        reaction: &ReactionChange,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let iid = change.number.to_string();
        let mut segments = vec![PROJECTS, change.repo.as_str(), MERGE_REQUESTS, iid.as_str()];
        if let Some(note) = &reaction.subject {
            note_on(&api, change, note)?;
            segments.extend([NOTES, note.as_str()]);
        }
        segments.push(AWARD_EMOJI);
        let name = reaction_name(reaction.reaction);
        let viewer = api.viewer()?;
        let awards: Vec<Award> = api.get_fresh(&segments, &[(PER_PAGE, PAGE_SIZE_TEXT)])?;
        let own = awards
            .into_iter()
            .find(|award| award.name == name && award.user.id == viewer.id);
        match (own, reaction.on) {
            (None, true) => {
                let _: IgnoredAny = api.send_json(Method::Post, &segments, &AwardBody { name })?;
            }
            (Some(award), false) => {
                let id = award.id.to_string();
                let response = api.delete(&[segments.as_slice(), &[id.as_str()]].concat())?;
                if !response.is_success() && response.status != NOT_FOUND {
                    return Err(refusal(&response));
                }
                connection.forget_answers();
            }
            _ => {}
        }
        Ok(())
    }
}

impl ChangeRequestTriage for GitLab {
    fn reviewer_candidates(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        query: &str,
    ) -> Result<Listing<Participant>, IntegrationError> {
        let api = Api::new(connection)?;
        let query = query.trim();
        let merge_request = merge_request(&api, change)?;
        let author = merge_request.author.as_ref().map(|author| author.id);
        let needle = query.to_lowercase();
        let mut users: Vec<User> = merge_request
            .reviewers
            .into_iter()
            .filter(|user| {
                [Some(&user.username), user.name.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|text| text.to_lowercase().contains(&needle))
            })
            .collect();
        let members = project_users(&api, &change.repo, query)?;
        let truncated = members.len() >= PAGE_SIZE;
        for member in members {
            if !users.iter().any(|user| user.id == member.id) {
                users.push(member);
            }
        }
        Ok(Listing {
            items: users
                .into_iter()
                .filter(|user| Some(user.id) != author)
                .map(Participant::from)
                .collect(),
            truncated,
        })
    }

    /// GitLab replaces the whole set, so the current reviewers are read
    /// fresh and the change applied to them.
    fn set_reviewers(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        reviewers: &ReviewerChange,
    ) -> Result<(), IntegrationError> {
        if reviewers
            .add
            .iter()
            .chain(&reviewers.remove)
            .any(|target| target.team)
        {
            return Err(IntegrationError::Invalid(NO_TEAMS.to_owned()));
        }
        let api = Api::new(connection)?;
        let current = fresh_merge_request(&api, change)?.reviewers;
        let mut ids: Vec<u64> = current
            .iter()
            .filter(|user| {
                !reviewers
                    .remove
                    .iter()
                    .any(|target| target.login.eq_ignore_ascii_case(&user.username))
            })
            .map(|user| user.id)
            .collect();
        for target in &reviewers.add {
            let id = member_id(&api, &change.repo, &target.login)?;
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            ids.push(NO_REVIEWERS);
        }
        let iid = change.number.to_string();
        let _: IgnoredAny = api.send_json(
            Method::Put,
            &[PROJECTS, change.repo.as_str(), MERGE_REQUESTS, &iid],
            &ReviewersBody { reviewer_ids: ids },
        )?;
        Ok(())
    }

    fn label_candidates(
        &self,
        connection: &Connection,
        repo: &RepoRef,
    ) -> Result<Listing<Label>, IntegrationError> {
        let labels: Vec<ProjectLabel> = Api::new(connection)?.get(
            &[PROJECTS, repo.as_str(), LABELS],
            &[(PER_PAGE, PAGE_SIZE_TEXT)],
        )?;
        Ok(Listing {
            truncated: labels.len() >= PAGE_SIZE,
            items: labels.into_iter().map(Label::from).collect(),
        })
    }

    fn set_labels(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        labels: &LabelChange,
    ) -> Result<(), IntegrationError> {
        if labels
            .add
            .iter()
            .chain(&labels.remove)
            .any(|label| label.contains(LABEL_SEPARATOR_CHAR))
        {
            return Err(IntegrationError::Invalid(COMMA_IN_LABEL.to_owned()));
        }
        let joined = |names: &[String]| (!names.is_empty()).then(|| names.join(LABEL_SEPARATOR));
        let iid = change.number.to_string();
        let _: IgnoredAny = Api::new(connection)?.send_json(
            Method::Put,
            &[PROJECTS, change.repo.as_str(), MERGE_REQUESTS, &iid],
            &LabelsBody {
                add_labels: joined(&labels.add),
                remove_labels: joined(&labels.remove),
            },
        )?;
        Ok(())
    }
}

/// Members of the project, its groups' included, whose name matches
/// `query`.
pub(super) fn project_users(
    api: &Api<'_>,
    repo: &RepoRef,
    query: &str,
) -> Result<Vec<User>, IntegrationError> {
    let mut params = vec![(PER_PAGE, PAGE_SIZE_TEXT)];
    if !query.is_empty() {
        params.push((SEARCH, query));
    }
    api.get(&[PROJECTS, repo.as_str(), USERS], &params)
}

/// The id of the member whose username is `login`.
fn member_id(api: &Api<'_>, repo: &RepoRef, login: &str) -> Result<u64, IntegrationError> {
    project_users(api, repo, login)?
        .into_iter()
        .find(|user| user.username.eq_ignore_ascii_case(login))
        .map(|user| user.id)
        .ok_or_else(|| IntegrationError::NotFound(format!("{login} {NOT_A_MEMBER}")))
}

/// The note `id` names, refused as not found unless it is a note of
/// `change` that people wrote.
fn note_on(api: &Api<'_>, change: &ChangeRequestRef, id: &str) -> Result<Note, IntegrationError> {
    let not_on = || IntegrationError::NotFound(format!("{id} {NOT_ON_MERGE_REQUEST}"));
    if id.parse::<u64>().is_err() {
        return Err(not_on());
    }
    let iid = change.number.to_string();
    match api.get_fresh::<Note>(
        &[
            PROJECTS,
            change.repo.as_str(),
            MERGE_REQUESTS,
            &iid,
            NOTES,
            id,
        ],
        &[],
    ) {
        Ok(note) if !note.system => Ok(note),
        Ok(_) | Err(IntegrationError::NotFound(_)) => Err(not_on()),
        Err(error) => Err(error),
    }
}

/// The note `id` names, refused unless the signed-in account wrote it.
fn own_note(api: &Api<'_>, change: &ChangeRequestRef, id: &str) -> Result<(), IntegrationError> {
    let note = note_on(api, change, id)?;
    let viewer = api.viewer()?;
    if note.author.is_some_and(|author| author.id == viewer.id) {
        Ok(())
    } else {
        Err(IntegrationError::Forbidden(NOT_OWN.to_owned()))
    }
}
