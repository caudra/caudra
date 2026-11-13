//! Pull requests, edited and triaged: the title and description, the
//! viewer's own comments, reactions, reviewers and labels. A comment is
//! read first and kept to its pull request, so an id from elsewhere is never
//! touched. Review comments are comments too, so the same routes serve them.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

use serde::Serialize;
use url::Url;

use super::api::{Api, Empty, MAX_PAGES, PAGE_SIZE, decode, repo_path};
use super::pulls::{COMMENTS, ISSUES, PULLS, REVIEWS, fresh_pull, pull};
use super::review::{BodyOnly, own};
use super::search::in_batches;
use super::wire::{
    IssueComment, LabelReply, PullReview, ReactionReply, ReviewComment, Team, UiSettings, User,
    drafted, reaction_groups, reaction_name, team_participant, undrafted,
};
use super::{Forge, version};
use crate::IntegrationError;
use crate::change_requests::{ChangeRequestEditing, ChangeRequestTriage};
use crate::connection::Connection;
use crate::model::{
    ChangeRequestEdit, ChangeRequestRef, Comment, Label, LabelChange, Listing, Participant,
    ReactionChange, ReactionGroup, RepoRef, ReviewerChange, ReviewerTarget,
};
use crate::transport::Method;

pub(super) const REACTIONS: &str = "reactions";
pub(super) const ORGS: &str = "orgs";
const LABELS: &str = "labels";
const REQUESTED_REVIEWERS: &str = "requested_reviewers";
const REVIEWERS: &str = "reviewers";
const TEAMS: &str = "teams";
const SETTINGS: &str = "settings";
const UI: &str = "ui";
const LIMIT: &str = "limit";
const PULLS_PAGE: &str = "pulls";
const ISSUES_PAGE: &str = "issues";
const TEAM_SEPARATOR: char = '/';
const NOT_FOUND: u16 = 404;
/// Only the newest comments of a long conversation show their reactions,
/// as each comment's take a request of their own.
const MAX_REACTION_READS: usize = 20;
pub(super) const NOT_ON_PULL_REQUEST: &str = "is not on this pull request";
pub(super) const NOT_OWN: &str = "Only your own comments can be changed";
pub(super) const REACTION_NOT_ALLOWED: &str = "This server does not offer that reaction";
pub(super) const NOT_A_LABEL: &str = "is not a label of this repository";

/// The reactions each connection's server allows, kept once read like its
/// version.
static ALLOWED_REACTIONS: LazyLock<Mutex<HashMap<String, Vec<String>>>> =
    LazyLock::new(Default::default);

#[derive(Serialize)]
struct EditBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<&'a str>,
}

#[derive(Serialize)]
struct ReactionBody {
    content: &'static str,
}

#[derive(Serialize)]
struct ReviewersBody<'a> {
    reviewers: Vec<&'a str>,
    team_reviewers: Vec<&'a str>,
}

#[derive(Serialize)]
struct LabelsBody {
    labels: Vec<u64>,
}

impl ChangeRequestEditing for Forge {
    /// A new title keeps the work-in-progress prefix the pull request has.
    fn edit(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        edit: &ChangeRequestEdit,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let title = match &edit.title {
            Some(title) if fresh_pull(&api, change)?.is_draft() => Some(drafted(title)),
            Some(title) => Some(undrafted(title).to_owned()),
            None => None,
        };
        let number = change.number.to_string();
        api.send_ok(
            Method::Patch,
            &repo_path(&change.repo, &[PULLS, &number])?,
            &EditBody {
                title: title.as_deref(),
                body: edit.body.as_deref(),
            },
        )
    }

    fn edit_comment(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        comment: &str,
        body: &str,
    ) -> Result<Comment, IntegrationError> {
        let api = Api::new(connection)?;
        let mut current = own_comment(&api, change, comment)?;
        let response = api.write(
            Method::Patch,
            &repo_path(&change.repo, &[ISSUES, COMMENTS, comment])?,
            &BodyOnly { body },
        )?;
        if !response.is_success() {
            return Err(api.refusal(&response));
        }
        if response.body.is_empty() {
            current.body = body.to_owned();
            return Ok(own(current));
        }
        Ok(own(
            decode::<IssueComment>(&response.body)?.into_comment(None)
        ))
    }

    fn delete_comment(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        comment: &str,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        own_comment(&api, change, comment)?;
        api.send_ok(
            Method::Delete,
            &repo_path(&change.repo, &[ISSUES, COMMENTS, comment])?,
            &Empty {},
        )
    }

    /// Both products add a reaction once and take back only the viewer's
    /// own. A reaction the server does not allow is refused before anything
    /// is sent.
    fn react(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        reaction: &ReactionChange,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let content = reaction_name(reaction.reaction);
        if !allowed_reactions(&api)?
            .iter()
            .any(|allowed| allowed == content)
        {
            return Err(IntegrationError::Unsupported(
                REACTION_NOT_ALLOWED.to_owned(),
            ));
        }
        let number = change.number.to_string();
        let segments = match &reaction.subject {
            Some(comment) => {
                comment_on(&api, change, comment)?;
                repo_path(&change.repo, &[ISSUES, COMMENTS, comment, REACTIONS])?
            }
            None => repo_path(&change.repo, &[ISSUES, &number, REACTIONS])?,
        };
        api.send_ok(
            if reaction.on {
                Method::Post
            } else {
                Method::Delete
            },
            &segments,
            &ReactionBody { content },
        )
    }
}

impl ChangeRequestTriage for Forge {
    /// Those already asked first, then everyone the repository lets review,
    /// then its organization's teams. A repository a person owns has none.
    fn reviewer_candidates(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        query: &str,
    ) -> Result<Listing<Participant>, IntegrationError> {
        let api = Api::new(connection)?;
        let pull = pull(&api, change)?;
        let owner = owner(&change.repo);
        let people: Vec<User> = api.get(&repo_path(&change.repo, &[REVIEWERS])?, &[])?;
        let teams = organization_teams(&api, owner)?;
        let truncated = teams.len() >= PAGE_SIZE;
        let author = pull.user.as_ref().map(|user| user.id);
        let requested = pull
            .requested_reviewers
            .iter()
            .flatten()
            .chain(&people)
            .filter(|user| Some(user.id) != author)
            .map(|user| Participant::from(user.clone()));
        let requested_teams = pull
            .requested_reviewers_teams
            .iter()
            .flatten()
            .chain(&teams);
        let needle = query.trim().to_lowercase();
        let mut items: Vec<Participant> = Vec::new();
        for participant in
            requested.chain(requested_teams.map(|team| team_participant(team, owner)))
        {
            let matches = [Some(&participant.login), participant.name.as_ref()]
                .into_iter()
                .flatten()
                .any(|text| text.to_lowercase().contains(&needle));
            let known = items.iter().any(|known| {
                known.team == participant.team
                    && known.login.eq_ignore_ascii_case(&participant.login)
            });
            if matches && !known {
                items.push(participant);
            }
        }
        Ok(Listing { items, truncated })
    }

    fn set_reviewers(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        reviewers: &ReviewerChange,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let number = change.number.to_string();
        let segments = repo_path(&change.repo, &[PULLS, &number, REQUESTED_REVIEWERS])?;
        for (method, targets) in [
            (Method::Post, &reviewers.add),
            (Method::Delete, &reviewers.remove),
        ] {
            if !targets.is_empty() {
                api.send_ok(method, &segments, &reviewers_body(targets))?;
            }
        }
        Ok(())
    }

    fn label_candidates(
        &self,
        connection: &Connection,
        repo: &RepoRef,
    ) -> Result<Listing<Label>, IntegrationError> {
        let (labels, truncated) = labels(&Api::new(connection)?, repo)?;
        Ok(Listing {
            items: labels.into_iter().map(Label::from).collect(),
            truncated,
        })
    }

    /// Both products set labels by id, so each name is looked up among the
    /// repository's and its organization's labels first.
    fn set_labels(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        labels: &LabelChange,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let (known, _) = self::labels(&api, &change.repo)?;
        let ids = |names: &[String]| -> Result<Vec<u64>, IntegrationError> {
            names.iter().map(|name| label_id(&known, name)).collect()
        };
        let (added, removed) = (ids(&labels.add)?, ids(&labels.remove)?);
        let number = change.number.to_string();
        let segments = repo_path(&change.repo, &[ISSUES, &number, LABELS])?;
        if !added.is_empty() {
            api.send_ok(Method::Post, &segments, &LabelsBody { labels: added })?;
        }
        for id in removed {
            let id = id.to_string();
            api.send_ok(
                Method::Delete,
                &[segments.as_slice(), &[id.as_str()]].concat(),
                &Empty {},
            )?;
        }
        Ok(())
    }
}

/// The reactions at `segments`, none where the server does not say.
pub(super) fn reactions_at(api: &Api<'_>, segments: &[&str], viewer: &User) -> Vec<ReactionGroup> {
    let limit = PAGE_SIZE.to_string();
    match api.get::<Option<Vec<ReactionReply>>>(segments, &[(LIMIT, &limit)]) {
        Ok(found) => reaction_groups(&found.unwrap_or_default(), viewer),
        Err(error) => {
            tracing::debug!(%error, "reactions unknown");
            Vec::new()
        }
    }
}

/// Fills in the reactions on the newest of `comments`, of `repo`, a few
/// reads at a time.
pub(super) fn with_reactions(
    api: &Api<'_>,
    repo: &RepoRef,
    mut comments: Vec<&mut Comment>,
    viewer: &User,
    max_in_flight: usize,
) {
    let start = comments.len().saturating_sub(MAX_REACTION_READS);
    let ids: Vec<String> = comments[start..]
        .iter()
        .map(|comment| comment.id.clone())
        .collect();
    let found = in_batches(&ids, max_in_flight, |id| {
        Ok(reactions_at(
            api,
            &repo_path(repo, &[ISSUES, COMMENTS, id, REACTIONS])?,
            viewer,
        ))
    });
    for (comment, groups) in comments[start..].iter_mut().zip(found) {
        comment.reactions = groups.unwrap_or_default();
    }
}

/// The reactions the server allows, as it names them.
fn allowed_reactions(api: &Api<'_>) -> Result<Vec<String>, IntegrationError> {
    let key = version::key(api.connection());
    let known = ALLOWED_REACTIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .cloned();
    if let Some(known) = known {
        return Ok(known);
    }
    let allowed = api
        .get::<UiSettings>(&[SETTINGS, UI], &[])?
        .allowed_reactions;
    ALLOWED_REACTIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key, allowed.clone());
    Ok(allowed)
}

/// A comment of a pull request and who wrote it.
struct Found {
    author: Option<User>,
    comment: Comment,
}

/// The comment `id` names, refused as not found unless it is on `change`.
/// Both products answer a review's line comment on the comment route with
/// no body, so it is looked up among the reviews' comments instead.
fn comment_on(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    id: &str,
) -> Result<Found, IntegrationError> {
    let not_on = || IntegrationError::NotFound(format!("{id} {NOT_ON_PULL_REQUEST}"));
    if id.parse::<u64>().is_err() {
        return Err(not_on());
    }
    let response = api.get_answer(&repo_path(&change.repo, &[ISSUES, COMMENTS, id])?)?;
    match response.status {
        NOT_FOUND => Err(not_on()),
        _ if !response.is_success() => Err(api.refusal(&response)),
        _ if response.body.is_empty() => review_comment_on(api, change, id)?.ok_or_else(not_on),
        _ => {
            let comment: IssueComment = decode(&response.body)?;
            if names(&comment.pull_request_url, change) || names(&comment.issue_url, change) {
                Ok(Found {
                    author: comment.user.clone(),
                    comment: comment.into_comment(None),
                })
            } else {
                Err(not_on())
            }
        }
    }
}

/// The line comment `id` of one of `change`'s reviews, if it is one.
fn review_comment_on(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    id: &str,
) -> Result<Option<Found>, IntegrationError> {
    let number = change.number.to_string();
    let (reviews, _) = api.pages::<PullReview>(
        &repo_path(&change.repo, &[PULLS, &number, REVIEWS])?,
        &[],
        MAX_PAGES,
    )?;
    for review in reviews.iter().filter(|review| review.comments_count > 0) {
        let review = review.id.to_string();
        let comments: Vec<ReviewComment> = api.get_fresh(
            &repo_path(&change.repo, &[PULLS, &number, REVIEWS, &review, COMMENTS])?,
            &[],
        )?;
        if let Some(comment) = comments
            .into_iter()
            .find(|comment| comment.id.to_string() == id)
        {
            return Ok(Some(Found {
                author: comment.user.clone(),
                comment: comment.into_comment(None),
            }));
        }
    }
    Ok(None)
}

/// The comment `id` names, refused unless the signed-in account wrote it.
fn own_comment(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    id: &str,
) -> Result<Comment, IntegrationError> {
    let found = comment_on(api, change, id)?;
    let viewer = api.viewer()?;
    if found.author.is_some_and(|author| author.id == viewer.id) {
        Ok(found.comment)
    } else {
        Err(IntegrationError::Forbidden(NOT_OWN.to_owned()))
    }
}

/// Whether the web page `url` is `change`'s, wherever the server is served
/// from.
fn names(url: &str, change: &ChangeRequestRef) -> bool {
    let Ok(url) = Url::parse(url) else {
        return false;
    };
    let Some(segments) = url.path_segments().map(Iterator::collect::<Vec<_>>) else {
        return false;
    };
    let number = change.number.to_string();
    match segments.as_slice() {
        [.., owner, name, page, found] => {
            [PULLS_PAGE, ISSUES_PAGE].contains(page)
                && *found == number
                && [*owner, *name]
                    .iter()
                    .zip(change.repo.segments())
                    .all(|(found, own)| found.eq_ignore_ascii_case(own))
        }
        _ => false,
    }
}

pub(super) fn owner(repo: &RepoRef) -> &str {
    repo.segments().next().unwrap_or_default()
}

/// The teams of the organization `owner`, none when `owner` is a person or
/// the account may not see them.
fn organization_teams(api: &Api<'_>, owner: &str) -> Result<Vec<Team>, IntegrationError> {
    let limit = PAGE_SIZE.to_string();
    match api.get(&[ORGS, owner, TEAMS], &[(LIMIT, &limit)]) {
        Err(IntegrationError::NotFound(_) | IntegrationError::Forbidden(_)) => Ok(Vec::new()),
        found => found,
    }
}

fn reviewers_body(targets: &[ReviewerTarget]) -> ReviewersBody<'_> {
    let (teams, people): (Vec<&ReviewerTarget>, Vec<&ReviewerTarget>) =
        targets.iter().partition(|target| target.team);
    ReviewersBody {
        reviewers: people.iter().map(|target| target.login.as_str()).collect(),
        team_reviewers: teams
            .iter()
            .map(|target| {
                target
                    .login
                    .rsplit_once(TEAM_SEPARATOR)
                    .map_or(target.login.as_str(), |(_, team)| team)
            })
            .collect(),
    }
}

/// The repository's labels and its organization's, and whether more were
/// left.
fn labels(api: &Api<'_>, repo: &RepoRef) -> Result<(Vec<LabelReply>, bool), IntegrationError> {
    let (mut labels, mut truncated) =
        api.pages::<LabelReply>(&repo_path(repo, &[LABELS])?, &[], MAX_PAGES)?;
    match api.pages::<LabelReply>(&[ORGS, owner(repo), LABELS], &[], MAX_PAGES) {
        Ok((shared, more)) => {
            labels.extend(shared);
            truncated |= more;
        }
        Err(IntegrationError::NotFound(_) | IntegrationError::Forbidden(_)) => {}
        Err(error) => return Err(error),
    }
    Ok((labels, truncated))
}

/// The id of the label named `name`, its exact spelling first.
fn label_id(labels: &[LabelReply], name: &str) -> Result<u64, IntegrationError> {
    labels
        .iter()
        .find(|label| label.name == name)
        .or_else(|| {
            labels
                .iter()
                .find(|label| label.name.eq_ignore_ascii_case(name))
        })
        .map(|label| label.id)
        .ok_or_else(|| IntegrationError::NotFound(format!("{name} {NOT_A_LABEL}")))
}
