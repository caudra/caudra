//! The GraphQL documents the integration sends, written by hand. Each names
//! the fragments it spreads, since GitHub refuses a document with one unused.

pub(super) struct Document {
    pub operation: &'static str,
    pub text: &'static str,
    pub fragments: &'static [&'static str],
}

const PERSON_FIELDS: &str = "fragment PersonFields on Actor { login url ... on User { name } }";

const SUMMARY_FIELDS: &str = "fragment SummaryFields on PullRequest {
  number title url state isDraft
  author { ...PersonFields }
  headRefName headRefOid baseRefName createdAt updatedAt
  comments { totalCount }
  reviewDecision additions deletions changedFiles
  commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
  labels(first: 100) { nodes { name color description } }
}";

const REACTION_FIELDS: &str = "fragment ReactionFields on ReactionGroup {
  content viewerHasReacted
  reactors(first: 3) { totalCount nodes { ... on Actor { login } } }
}";

const REQUESTED_REVIEWER_FIELDS: &str = "fragment RequestedReviewerFields on RequestedReviewer {
  ... on User { login name }
  ... on Team { combinedSlug name }
}";

const ISSUE_COMMENT_FIELDS: &str = "fragment IssueCommentFields on IssueComment {
  id author { ...PersonFields } body createdAt updatedAt url
  viewerDidAuthor viewerCanUpdate viewerCanDelete
  reactionGroups { ...ReactionFields }
}";

const REVIEW_FIELDS: &str = "fragment ReviewFields on PullRequestReview {
  id author { ...PersonFields } state body submittedAt
  reactionGroups { ...ReactionFields }
}";

const REVIEW_COMMENT_FIELDS: &str = "fragment ReviewCommentFields on PullRequestReviewComment {
  id author { ...PersonFields } body createdAt updatedAt url
  viewerDidAuthor viewerCanUpdate viewerCanDelete
  reactionGroups { ...ReactionFields }
}";

/// Where a comment or review belongs, and what the viewer may do to it.
const SUBJECT_FIELDS: &str = "fragment SubjectFields on PullRequest {
  number repository { nameWithOwner }
}";

pub(super) const LIST: Document = Document {
    operation: "ChangeRequestList",
    text: "query ChangeRequestList($owner: String!, $name: String!, $states: [PullRequestState!], $head: String, $first: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(states: $states, headRefName: $head, first: $first, after: $after, orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes { ...SummaryFields }
    }
  }
}",
    fragments: &[SUMMARY_FIELDS, PERSON_FIELDS],
};

pub(super) const SUMMARY: Document = Document {
    operation: "ChangeRequestSummary",
    text: "query ChangeRequestSummary($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) { ...SummaryFields }
  }
}",
    fragments: &[SUMMARY_FIELDS, PERSON_FIELDS],
};

pub(super) const DETAIL: Document = Document {
    operation: "ChangeRequestDetail",
    text: "query ChangeRequestDetail($owner: String!, $name: String!, $number: Int!, $pullHead: String!) {
  repository(owner: $owner, name: $name) {
    viewerPermission autoMergeAllowed mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed
    pullRequest(number: $number) {
      ...SummaryFields
      body locked mergeStateStatus viewerCanUpdate viewerCanUpdateBranch viewerDidAuthor
      headRepository { viewerPermission }
      isCrossRepository isMergeQueueEnabled
      autoMergeRequest { mergeMethod enabledBy { ...PersonFields } }
      baseRef { compare(headRef: $pullHead) { behindBy } }
      reactionGroups { ...ReactionFields }
      reviewRequests(first: 100) { nodes { requestedReviewer { ...RequestedReviewerFields } } }
      conversation: comments(first: 100) {
        pageInfo { hasNextPage endCursor }
        nodes { ...IssueCommentFields }
      }
      reviews(first: 100) {
        pageInfo { hasNextPage endCursor }
        nodes { ...ReviewFields }
      }
    }
  }
}",
    fragments: &[
        SUMMARY_FIELDS,
        ISSUE_COMMENT_FIELDS,
        REVIEW_FIELDS,
        REACTION_FIELDS,
        REQUESTED_REVIEWER_FIELDS,
        PERSON_FIELDS,
    ],
};

/// The sizes of a changed file's two blobs, each `$old` or `$new` a
/// `commit:path` expression asked for only when its flag is set.
pub(super) const BLOB_SIZES: Document = Document {
    operation: "ChangeRequestBlobSizes",
    text: "query ChangeRequestBlobSizes($owner: String!, $name: String!, $old: String, $new: String, $withOld: Boolean!, $withNew: Boolean!) {
  repository(owner: $owner, name: $name) {
    old: object(expression: $old) @include(if: $withOld) { ... on Blob { byteSize } }
    new: object(expression: $new) @include(if: $withNew) { ... on Blob { byteSize } }
  }
}",
    fragments: &[],
};

pub(super) const COMMENTS: Document = Document {
    operation: "ChangeRequestComments",
    text: "query ChangeRequestComments($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      conversation: comments(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes { ...IssueCommentFields }
      }
    }
  }
}",
    fragments: &[ISSUE_COMMENT_FIELDS, REACTION_FIELDS, PERSON_FIELDS],
};

pub(super) const REVIEWS: Document = Document {
    operation: "ChangeRequestReviews",
    text: "query ChangeRequestReviews($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      reviews(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes { ...ReviewFields }
      }
    }
  }
}",
    fragments: &[REVIEW_FIELDS, REACTION_FIELDS, PERSON_FIELDS],
};

pub(super) const THREADS: Document = Document {
    operation: "ChangeRequestThreads",
    text: "query ChangeRequestThreads($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      reviewThreads(first: 50, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes {
          id path line startLine diffSide isResolved isOutdated
          viewerCanResolve viewerCanUnresolve viewerCanReply
          comments(first: 100) { nodes { ...ReviewCommentFields } }
        }
      }
    }
  }
}",
    fragments: &[REVIEW_COMMENT_FIELDS, REACTION_FIELDS, PERSON_FIELDS],
};

pub(super) const REPLY: Document = Document {
    operation: "ChangeRequestReply",
    text: "mutation ChangeRequestReply($thread: ID!, $body: String!) {
  addPullRequestReviewThreadReply(input: {pullRequestReviewThreadId: $thread, body: $body}) {
    comment { ...ReviewCommentFields }
  }
}",
    fragments: &[REVIEW_COMMENT_FIELDS, REACTION_FIELDS, PERSON_FIELDS],
};

pub(super) const RESOLVE: Document = Document {
    operation: "ChangeRequestResolve",
    text: "mutation ChangeRequestResolve($thread: ID!) {
  resolveReviewThread(input: {threadId: $thread}) { thread { id } }
}",
    fragments: &[],
};

pub(super) const UNRESOLVE: Document = Document {
    operation: "ChangeRequestUnresolve",
    text: "mutation ChangeRequestUnresolve($thread: ID!) {
  unresolveReviewThread(input: {threadId: $thread}) { thread { id } }
}",
    fragments: &[],
};

pub(super) const READY: Document = Document {
    operation: "ChangeRequestReady",
    text: "mutation ChangeRequestReady($pull: ID!) {
  markPullRequestReadyForReview(input: {pullRequestId: $pull}) { pullRequest { id } }
}",
    fragments: &[],
};

pub(super) const DRAFT: Document = Document {
    operation: "ChangeRequestDraft",
    text: "mutation ChangeRequestDraft($pull: ID!) {
  convertPullRequestToDraft(input: {pullRequestId: $pull}) { pullRequest { id } }
}",
    fragments: &[],
};

pub(super) const SUBJECT: Document = Document {
    operation: "ChangeRequestSubject",
    text: "query ChangeRequestSubject($id: ID!) {
  node(id: $id) {
    __typename
    ... on IssueComment { viewerDidAuthor viewerCanUpdate viewerCanDelete pullRequest { ...SubjectFields } }
    ... on PullRequestReviewComment { viewerDidAuthor viewerCanUpdate viewerCanDelete pullRequest { ...SubjectFields } }
    ... on PullRequestReview { pullRequest { ...SubjectFields } }
  }
}",
    fragments: &[SUBJECT_FIELDS],
};

pub(super) const EDIT_ISSUE_COMMENT: Document = Document {
    operation: "ChangeRequestEditIssueComment",
    text: "mutation ChangeRequestEditIssueComment($id: ID!, $body: String!) {
  updateIssueComment(input: {id: $id, body: $body}) { issueComment { ...IssueCommentFields } }
}",
    fragments: &[ISSUE_COMMENT_FIELDS, REACTION_FIELDS, PERSON_FIELDS],
};

pub(super) const EDIT_REVIEW_COMMENT: Document = Document {
    operation: "ChangeRequestEditReviewComment",
    text: "mutation ChangeRequestEditReviewComment($id: ID!, $body: String!) {
  updatePullRequestReviewComment(input: {pullRequestReviewCommentId: $id, body: $body}) {
    pullRequestReviewComment { ...ReviewCommentFields }
  }
}",
    fragments: &[REVIEW_COMMENT_FIELDS, REACTION_FIELDS, PERSON_FIELDS],
};

pub(super) const DELETE_ISSUE_COMMENT: Document = Document {
    operation: "ChangeRequestDeleteIssueComment",
    text: "mutation ChangeRequestDeleteIssueComment($id: ID!) {
  deleteIssueComment(input: {id: $id}) { clientMutationId }
}",
    fragments: &[],
};

pub(super) const DELETE_REVIEW_COMMENT: Document = Document {
    operation: "ChangeRequestDeleteReviewComment",
    text: "mutation ChangeRequestDeleteReviewComment($id: ID!) {
  deletePullRequestReviewComment(input: {id: $id}) { clientMutationId }
}",
    fragments: &[],
};

pub(super) const ADD_REACTION: Document = Document {
    operation: "ChangeRequestAddReaction",
    text: "mutation ChangeRequestAddReaction($subject: ID!, $content: ReactionContent!) {
  addReaction(input: {subjectId: $subject, content: $content}) { clientMutationId }
}",
    fragments: &[],
};

pub(super) const REMOVE_REACTION: Document = Document {
    operation: "ChangeRequestRemoveReaction",
    text: "mutation ChangeRequestRemoveReaction($subject: ID!, $content: ReactionContent!) {
  removeReaction(input: {subjectId: $subject, content: $content}) { clientMutationId }
}",
    fragments: &[],
};

pub(super) const REVIEWER_CANDIDATES: Document = Document {
    operation: "ChangeRequestReviewerCandidates",
    text: "query ChangeRequestReviewerCandidates($owner: String!, $name: String!, $number: Int!, $query: String) {
  repository(owner: $owner, name: $name) {
    assignableUsers(first: 100, query: $query) { nodes { login name } }
    pullRequest(number: $number) {
      author { login }
      reviewRequests(first: 100) { nodes { requestedReviewer { ...RequestedReviewerFields } } }
    }
  }
}",
    fragments: &[REQUESTED_REVIEWER_FIELDS],
};

pub(super) const LABELS: Document = Document {
    operation: "ChangeRequestLabels",
    text: "query ChangeRequestLabels($owner: String!, $name: String!) {
  repository(owner: $owner, name: $name) {
    labels(first: 100, orderBy: {field: NAME, direction: ASC}) {
      pageInfo { hasNextPage endCursor }
      nodes { name color description }
    }
  }
}",
    fragments: &[],
};

pub(super) const VIEWED_FILES: Document = Document {
    operation: "ChangeRequestViewedFiles",
    text: "query ChangeRequestViewedFiles($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      files(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes { path viewerViewedState }
      }
    }
  }
}",
    fragments: &[],
};

/// The operation that marks files viewed or not, one aliased mutation per
/// path, built by [`mark_viewed`].
pub(super) const MARK_VIEWED: &str = "ChangeRequestMarkViewed";
/// The variable naming the pull request, and the prefix of each path's.
pub(super) const PULL_VARIABLE: &str = "pull";
pub(super) const PATH_VARIABLE: &str = "p";
const MARK_FIELD: &str = "markFileAsViewed";
const UNMARK_FIELD: &str = "unmarkFileAsViewed";

/// A document marking `count` paths, each passed as `$p<index>` beside the
/// pull request's `$pull`.
pub(super) fn mark_viewed(count: usize, viewed: bool) -> String {
    let field = if viewed { MARK_FIELD } else { UNMARK_FIELD };
    let parameters: String = (0..count)
        .map(|index| format!(", ${PATH_VARIABLE}{index}: String!"))
        .collect();
    let fields: String = (0..count)
        .map(|index| {
            format!(
                "\n  f{index}: {field}(input: {{pullRequestId: ${PULL_VARIABLE}, path: ${PATH_VARIABLE}{index}}}) {{ clientMutationId }}"
            )
        })
        .collect();
    format!("mutation {MARK_VIEWED}(${PULL_VARIABLE}: ID!{parameters}) {{{fields}\n}}")
}

/// What a branch action checks right before it acts.
pub(super) const BRANCH_STATE: Document = Document {
    operation: "ChangeRequestBranchState",
    text: "query ChangeRequestBranchState($owner: String!, $name: String!, $number: Int!, $pullHead: String!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      id state headRefName headRefOid baseRefName isCrossRepository
      headRef { target { oid } }
      headRepository { id defaultBranchRef { name } }
      baseRef { compare(headRef: $pullHead) { behindBy } }
    }
  }
}",
    fragments: &[],
};

pub(super) const UPDATE_BRANCH: Document = Document {
    operation: "ChangeRequestUpdateBranch",
    text: "mutation ChangeRequestUpdateBranch($pull: ID!, $head: GitObjectID!, $method: PullRequestBranchUpdateMethod!) {
  updatePullRequestBranch(input: {pullRequestId: $pull, expectedHeadOid: $head, updateMethod: $method}) {
    pullRequest { id }
  }
}",
    fragments: &[],
};

pub(super) const DELETE_BRANCH: Document = Document {
    operation: "ChangeRequestDeleteBranch",
    text: "mutation ChangeRequestDeleteBranch($repository: ID!, $ref: GitRefname!, $before: GitObjectID!, $after: GitObjectID!) {
  updateRefs(input: {repositoryId: $repository, refUpdates: [{name: $ref, beforeOid: $before, afterOid: $after}]}) {
    clientMutationId
  }
}",
    fragments: &[],
};

pub(super) const ENABLE_AUTO_MERGE: Document = Document {
    operation: "ChangeRequestEnableAutoMerge",
    text: "mutation ChangeRequestEnableAutoMerge($pull: ID!, $head: GitObjectID!, $method: PullRequestMergeMethod!) {
  enablePullRequestAutoMerge(input: {pullRequestId: $pull, expectedHeadOid: $head, mergeMethod: $method}) {
    pullRequest { id }
  }
}",
    fragments: &[],
};

pub(super) const DISABLE_AUTO_MERGE: Document = Document {
    operation: "ChangeRequestDisableAutoMerge",
    text: "mutation ChangeRequestDisableAutoMerge($pull: ID!) {
  disablePullRequestAutoMerge(input: {pullRequestId: $pull}) { pullRequest { id } }
}",
    fragments: &[],
};

pub(super) const REVERT: Document = Document {
    operation: "ChangeRequestRevert",
    text: "mutation ChangeRequestRevert($pull: ID!) {
  revertPullRequest(input: {pullRequestId: $pull}) { revertPullRequest { ...SummaryFields } }
}",
    fragments: &[SUMMARY_FIELDS, PERSON_FIELDS],
};

const SEARCH_ROW_FIELDS: &str = "fragment SearchRowFields on PullRequest {
  ...SummaryFields
  repository { nameWithOwner }
  mergeable mergeStateStatus
  reviewRequests(first: 100) { nodes { requestedReviewer { ...RequestedReviewerFields } } }
}";

pub(super) const SEARCH: Document = Document {
    operation: "ChangeRequestSearch",
    text: "query ChangeRequestSearch($query: String!, $first: Int!, $after: String) {
  viewer { login }
  search(query: $query, type: ISSUE, first: $first, after: $after) {
    pageInfo { hasNextPage endCursor }
    nodes { __typename ...SearchRowFields }
  }
}",
    fragments: &[
        SEARCH_ROW_FIELDS,
        SUMMARY_FIELDS,
        REQUESTED_REVIEWER_FIELDS,
        PERSON_FIELDS,
    ],
};

/// One repository's pull requests read without search, for a repository
/// search does not cover.
pub(super) const REPOSITORY_PULLS: Document = Document {
    operation: "ChangeRequestRepositoryPulls",
    text: "query ChangeRequestRepositoryPulls($owner: String!, $name: String!, $states: [PullRequestState!], $first: Int!) {
  viewer { login }
  repository(owner: $owner, name: $name) {
    pullRequests(states: $states, first: $first, orderBy: {field: UPDATED_AT, direction: DESC}) {
      nodes { ...SearchRowFields }
    }
  }
}",
    fragments: &[
        SEARCH_ROW_FIELDS,
        SUMMARY_FIELDS,
        REQUESTED_REVIEWER_FIELDS,
        PERSON_FIELDS,
    ],
};

pub(super) const COVERAGE: &str = "ChangeRequestCoverage";
pub(super) const STATS: &str = "ChangeRequestStats";
pub(super) const SEARCH_ALIAS: &str = "s";
pub(super) const REPOSITORY_ALIAS: &str = "r";
pub(super) const CHANGE_ALIAS: &str = "c";

/// Whether search covers each of `count` repositories, and whether each has
/// any pull request at all, passed as `$q<index>`, `$o<index>` and
/// `$n<index>`.
pub(super) fn coverage(count: usize) -> String {
    let parameters: Vec<String> = (0..count)
        .map(|index| format!("$q{index}: String!, $o{index}: String!, $n{index}: String!"))
        .collect();
    let fields: String = (0..count)
        .map(|index| {
            format!(
                "\n  {SEARCH_ALIAS}{index}: search(query: $q{index}, type: ISSUE, first: 1) {{ issueCount }}\n  {REPOSITORY_ALIAS}{index}: repository(owner: $o{index}, name: $n{index}) {{ pullRequests(first: 1) {{ totalCount }} }}"
            )
        })
        .collect();
    format!("query {COVERAGE}({}) {{{fields}\n}}", parameters.join(", "))
}

/// The changed lines of `count` pull requests, passed as `$o<index>`,
/// `$n<index>` and `$k<index>`.
pub(super) fn stats(count: usize) -> String {
    let parameters: Vec<String> = (0..count)
        .map(|index| format!("$o{index}: String!, $n{index}: String!, $k{index}: Int!"))
        .collect();
    let fields: String = (0..count)
        .map(|index| {
            format!(
                "\n  {CHANGE_ALIAS}{index}: repository(owner: $o{index}, name: $n{index}) {{ pullRequest(number: $k{index}) {{ additions deletions changedFiles }} }}"
            )
        })
        .collect();
    format!("query {STATS}({}) {{{fields}\n}}", parameters.join(", "))
}

const REPOSITORY_FIELDS: &str = "fragment RepositoryFields on Repository {
  nameWithOwner description isPrivate url sshUrl defaultBranchRef { name } updatedAt
}";

pub(super) const VIEWER_REPOSITORIES: Document = Document {
    operation: "RepositoryList",
    text: "query RepositoryList($first: Int!, $after: String) {
  viewer {
    repositories(first: $first, after: $after, orderBy: {field: UPDATED_AT, direction: DESC}, affiliations: [OWNER, COLLABORATOR, ORGANIZATION_MEMBER], ownerAffiliations: [OWNER, COLLABORATOR, ORGANIZATION_MEMBER]) {
      pageInfo { hasNextPage endCursor }
      nodes { ...RepositoryFields }
    }
  }
}",
    fragments: &[REPOSITORY_FIELDS],
};

pub(super) const REPOSITORY_SEARCH: Document = Document {
    operation: "RepositorySearch",
    text: "query RepositorySearch($query: String!, $first: Int!, $after: String) {
  search(query: $query, type: REPOSITORY, first: $first, after: $after) {
    pageInfo { hasNextPage endCursor }
    nodes { __typename ...RepositoryFields }
  }
}",
    fragments: &[REPOSITORY_FIELDS],
};

pub(super) const OWNERS: Document = Document {
    operation: "RepositoryOwners",
    text: "query RepositoryOwners {
  viewer {
    login name
    organizations(first: 100) { nodes { login name viewerCanCreateRepositories } }
  }
}",
    fragments: &[],
};
