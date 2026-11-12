//! Pull requests, triaged: who is asked to review and which labels apply.

use serde::Serialize;
use serde::de::IgnoredAny;

use super::GitHub;
use super::api::{Api, refusal_message};
use super::pulls::{PULLS, REPOS, not_found, owner_and_name};
use super::queries::{LABELS, REVIEWER_CANDIDATES};
use super::review::ISSUES;
use super::wire::{CandidateRepository, RepositoryData, RepositoryLabels};
use crate::IntegrationError;
use crate::change_requests::ChangeRequestTriage;
use crate::connection::Connection;
use crate::model::{
    ChangeRequestRef, Label, LabelChange, Listing, Participant, RepoRef, ReviewerChange,
    ReviewerTarget,
};
use crate::transport::Method;

const REQUESTED_REVIEWERS: &str = "requested_reviewers";
const LABELS_SEGMENT: &str = "labels";
/// As many as one page of `assignableUsers` holds.
const CANDIDATE_PAGE: usize = 100;
const TEAM_SEPARATOR: char = '/';
/// GitHub's answer when a label to take off is not on the pull request.
const NOT_FOUND_STATUS: u16 = 404;
const NO_LABELS: &str = "was not found";

#[derive(Serialize)]
struct CandidateVariables<'a> {
    owner: &'a str,
    name: &'a str,
    number: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    query: Option<&'a str>,
}

#[derive(Serialize)]
struct RepoVariables<'a> {
    owner: &'a str,
    name: &'a str,
}

#[derive(Serialize)]
struct ReviewersBody<'a> {
    reviewers: Vec<&'a str>,
    team_reviewers: Vec<&'a str>,
}

impl<'a> ReviewersBody<'a> {
    /// Users by login and teams by slug, the part of `org/team` after the
    /// organization.
    fn of(targets: &'a [ReviewerTarget]) -> Self {
        let (teams, users): (Vec<_>, Vec<_>) = targets.iter().partition(|target| target.team);
        Self {
            reviewers: users.iter().map(|user| user.login.as_str()).collect(),
            team_reviewers: teams
                .iter()
                .map(|team| {
                    team.login
                        .split_once(TEAM_SEPARATOR)
                        .map_or(team.login.as_str(), |(_, slug)| slug)
                })
                .collect(),
        }
    }
}

#[derive(Serialize)]
struct LabelsBody<'a> {
    labels: &'a [String],
}

impl ChangeRequestTriage for GitHub {
    fn reviewer_candidates(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        query: &str,
    ) -> Result<Listing<Participant>, IntegrationError> {
        let (owner, name) = owner_and_name(&change.repo)?;
        let query = query.trim();
        let data: RepositoryData<CandidateRepository> = Api::new(connection)?.query(
            &REVIEWER_CANDIDATES,
            &CandidateVariables {
                owner,
                name,
                number: change.number,
                query: Some(query).filter(|query| !query.is_empty()),
            },
        )?;
        let repository = data.repository.ok_or_else(|| not_found(change))?;
        let pull = repository.pull_request.ok_or_else(|| not_found(change))?;
        let author = pull.author.map(|author| author.login);
        let needle = query.to_lowercase();
        let wanted = |participant: &Participant| {
            let authored = !participant.team && author.as_ref() == Some(&participant.login);
            !authored
                && [Some(&participant.login), participant.name.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|text| text.to_lowercase().contains(&needle))
        };
        let mut items: Vec<Participant> = pull
            .review_requests
            .map(|requests| requests.nodes)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|request| request.requested_reviewer?.participant())
            .filter(wanted)
            .collect();
        let users = repository.assignable_users.nodes;
        let truncated = users.len() >= CANDIDATE_PAGE;
        for user in users {
            let listed = items
                .iter()
                .any(|item| !item.team && item.login == user.login);
            if listed || author.as_ref() == Some(&user.login) {
                continue;
            }
            items.push(Participant {
                login: user.login,
                name: user.name.filter(|name| !name.is_empty()),
                team: false,
            });
        }
        Ok(Listing { items, truncated })
    }

    fn set_reviewers(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        reviewers: &ReviewerChange,
    ) -> Result<(), IntegrationError> {
        let (owner, name) = owner_and_name(&change.repo)?;
        let number = change.number.to_string();
        let api = Api::new(connection)?;
        let path = [REPOS, owner, name, PULLS, &number, REQUESTED_REVIEWERS];
        for (method, targets) in [
            (Method::Post, &reviewers.add),
            (Method::Delete, &reviewers.remove),
        ] {
            if !targets.is_empty() {
                let _: IgnoredAny = api.send_json(method, &path, &ReviewersBody::of(targets))?;
            }
        }
        Ok(())
    }

    /// The first page of the repository's labels by name. A label applied to
    /// a change request may lie past it, which the caller adds from the
    /// change request itself.
    fn label_candidates(
        &self,
        connection: &Connection,
        repo: &RepoRef,
    ) -> Result<Listing<Label>, IntegrationError> {
        let (owner, name) = owner_and_name(repo)?;
        let data: RepositoryData<RepositoryLabels> =
            Api::new(connection)?.query(&LABELS, &RepoVariables { owner, name })?;
        let labels = data
            .repository
            .and_then(|repository| repository.labels)
            .ok_or_else(|| IntegrationError::NotFound(format!("{repo} {NO_LABELS}")))?;
        Ok(Listing {
            truncated: labels.page_info.cursor().is_some(),
            items: labels.nodes.into_iter().map(Label::from).collect(),
        })
    }

    /// Adds in one call and takes off one label at a time, as GitHub offers.
    /// A label already off counts as taken off.
    fn set_labels(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        labels: &LabelChange,
    ) -> Result<(), IntegrationError> {
        let (owner, name) = owner_and_name(&change.repo)?;
        let number = change.number.to_string();
        let api = Api::new(connection)?;
        if !labels.add.is_empty() {
            let _: IgnoredAny = api.send_json(
                Method::Post,
                &[REPOS, owner, name, ISSUES, &number, LABELS_SEGMENT],
                &LabelsBody {
                    labels: &labels.add,
                },
            )?;
        }
        for label in &labels.remove {
            let response =
                api.delete(&[REPOS, owner, name, ISSUES, &number, LABELS_SEGMENT, label])?;
            if !response.is_success() && response.status != NOT_FOUND_STATUS {
                return Err(IntegrationError::from_status(
                    response.status,
                    refusal_message(&response),
                ));
            }
        }
        Ok(())
    }
}
