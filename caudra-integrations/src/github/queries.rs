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
}";

const ISSUE_COMMENT_FIELDS: &str = "fragment IssueCommentFields on IssueComment {
  id author { ...PersonFields } body createdAt updatedAt url
}";

const REVIEW_FIELDS: &str = "fragment ReviewFields on PullRequestReview {
  id author { ...PersonFields } state body submittedAt
}";

const REVIEW_COMMENT_FIELDS: &str = "fragment ReviewCommentFields on PullRequestReviewComment {
  id author { ...PersonFields } body createdAt updatedAt url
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
    text: "query ChangeRequestDetail($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    viewerPermission
    pullRequest(number: $number) {
      ...SummaryFields
      body locked mergeStateStatus viewerCanUpdate viewerDidAuthor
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
        PERSON_FIELDS,
    ],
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
    fragments: &[ISSUE_COMMENT_FIELDS, PERSON_FIELDS],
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
    fragments: &[REVIEW_FIELDS, PERSON_FIELDS],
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
    fragments: &[REVIEW_COMMENT_FIELDS, PERSON_FIELDS],
};

pub(super) const REPLY: Document = Document {
    operation: "ChangeRequestReply",
    text: "mutation ChangeRequestReply($thread: ID!, $body: String!) {
  addPullRequestReviewThreadReply(input: {pullRequestReviewThreadId: $thread, body: $body}) {
    comment { ...ReviewCommentFields }
  }
}",
    fragments: &[REVIEW_COMMENT_FIELDS, PERSON_FIELDS],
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
