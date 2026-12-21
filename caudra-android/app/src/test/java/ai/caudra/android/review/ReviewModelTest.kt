package ai.caudra.android.review

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val HEAD = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
private const val PARENT = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
private const val SESSION = "s1"
private const val OTHER_SESSION = "s2"

private val graphPage = """
{
  "commits": [
    {"id": "$HEAD", "summary": "Add parser", "body": null, "author": "Ada", "email": "ada@example.com",
     "committed": 1700000000, "parents": ["$PARENT"], "refs": [{"kind": "tag", "name": "v1"}, {"kind": "head", "name": "main"}],
     "boundary": false},
    {"id": "$PARENT", "summary": "Start", "body": "First commit", "author": "Ada", "email": "ada@example.com",
     "committed": 1690000000, "parents": [], "refs": [], "boundary": false, "remote_only": true}
  ],
  "origins": {"$HEAD": {"session": "$SESSION", "title": "Parser work", "cwd": "/work"}},
  "next": null, "head": "$HEAD", "shallow": false,
  "layout": {
    "rows": [
      {"id": null, "kind": "outgoing", "column": 0, "color": "current", "input": [], "output": [{"id": "$HEAD", "color": "current"}]},
      {"id": "$HEAD", "kind": "head", "column": 0, "color": "current", "input": [{"id": "$HEAD", "color": "current"}],
       "output": [{"id": "$PARENT", "color": {"palette": 3}}]},
      {"id": "$PARENT", "kind": "node", "column": 0, "color": {"palette": 3}, "input": [{"id": "$PARENT", "color": {"palette": 3}}], "output": []}
    ],
    "max_lanes": 1
  },
  "upstream": {"name": "origin/main", "tip": "$PARENT", "ahead": 1, "behind": 0, "merge_base": "$PARENT"}
}
""".trimIndent()

private val diffReply = """
{
  "path": "src/lib.rs", "old": "one\ntwo\nthree\nfour\nfive\n", "new": "one\n2\nthree\nfour\nfive\nsix\n", "binary": false,
  "structure": {
    "version": 1, "engine": "line:test", "stat": {"added": 2, "removed": 1},
    "old_hash": "${"0".repeat(64)}", "new_hash": "${"1".repeat(64)}", "moves": [],
    "hunks": [{
      "before_start": 1, "after_start": 1, "kind": "Edited", "scope": "fn main", "folds": [[2, 4]],
      "rows": [["=", 1, 1], ["~", 2, 2, [[0, 3, "c"]], [[0, 1, "c"]]], ["=", 3, 3], ["=", 4, 4], ["=", 5, 5], ["+", 6, []]]
    }]
  }
}
""".trimIndent()

class ReviewModelTest {
    @Test
    fun parse_graph_reads_rows_commits_and_origins() {
        val page = parseGraph(graphPage)

        assertEquals(listOf(RowKind.Outgoing, RowKind.Head, RowKind.Node), page.items.map { it.row.kind })
        assertNull(page.items[0].commit)
        assertEquals(HEAD, page.items[1].commit?.id)
        assertEquals(Paint.Palette(3), page.items[2].row.color)
        assertTrue(page.items[2].commit!!.remoteOnly)
        assertEquals(SESSION, page.origins[HEAD]?.session)
        assertNull(page.next)
        assertEquals(PARENT to HEAD, markerRange(RowKind.Outgoing, page.head, page.upstream))
        assertEquals(PARENT to PARENT, markerRange(RowKind.Incoming, page.head, page.upstream))
    }

    @Test
    fun shown_refs_put_the_head_first_and_drop_a_detached_head() {
        val refs = listOf(GitRef(RefKind.Tag, "v1"), GitRef(RefKind.Head, "HEAD"), GitRef(RefKind.Branch, "dev"), GitRef(RefKind.Head, "main"))

        assertEquals(listOf("main", "dev", "v1"), shownRefs(refs).map { it.name })
    }

    @Test
    fun search_matches_text_and_hash_prefixes() {
        val item = parseGraph(graphPage).items[1]

        assertTrue(matches(item, "PARSER"))
        assertTrue(matches(item, "aaaa"))
        assertFalse(matches(item, "aaa"))
        assertFalse(matches(item, "  "))
    }

    @Test
    fun diff_lines_fold_unchanged_rows_until_opened() {
        val diff = parseDiff(diffReply)
        val folded = diffLines(diff, emptySet())

        assertEquals("@@ -1 +1 @@ fn main", (folded[0] as DiffLine.Header).text)
        val removed = folded[2] as DiffLine.Text
        assertEquals(LineKind.Removed to "two", removed.kind to removed.text)
        assertEquals(listOf(Span(0, 3, "c")), removed.spans)
        assertEquals(DiffLine.Fold("0:2", 2), folded[4])
        assertEquals("six", (folded.last() as DiffLine.Text).text)

        val opened = diffLines(diff, setOf("0:2"))
        assertEquals(listOf("three", "four"), opened.subList(4, 6).map { (it as DiffLine.Text).text })
    }

    @Test
    fun a_fix_draft_quotes_the_changed_rows_of_its_hunk() {
        val diff = parseDiff(diffReply)
        val preview = hunkPreview(diff, diff.hunks!!.single())!!

        assertEquals(
            "Fix this change in src/lib.rs:2 (new side, commit $HEAD).\n-two\n+2\n+six",
            fixDraft(diff.path, preview, "commit $HEAD"),
        )
    }

    @Test
    fun a_summary_fence_outgrows_the_backticks_it_quotes() {
        val block = summaryBlock("sheet.xlsx", "cell ````` changed")

        assertTrue(block.startsWith("The fenced text below"))
        assertTrue(block.contains("\n``````\nChanges to \"sheet.xlsx\" in its diff:\ncell ````` changed\n``````"))
        assertTrue(summarized("Board.Excalidraw"))
        assertFalse(summarized("main.rs"))
    }

    @Test
    fun a_check_draft_names_the_log_or_says_there_is_none() {
        val failed = Check("build", "completed", "failure", "https://ci.example/1", "error: missing semicolon")
        val bare = Check("lint", "completed", "timed_out", null, null)

        assertEquals(
            "Fix the failed check build at $HEAD.\nLog: https://ci.example/1\nNo file or line reported.\nerror: missing semicolon",
            checkDraft(failed, HEAD),
        )
        assertEquals("Fix the failed check lint at $HEAD.\nNo log link reported.\nNo file or line reported.", checkDraft(bare, HEAD))
        assertTrue(bare.failed)
        assertFalse(Check("docs", "completed", "success", null, null).failed)
    }

    @Test
    fun checks_label_tells_stale_unknown_and_unrun_apart() {
        val request = ChangeRequest(1, "Fix", "https://example/pr/1", "open", "dev", HEAD, "failure", null)

        assertEquals("Stale · moved", checksLabel(Review(request, emptyList(), stale = "moved")))
        assertEquals("Unknown", checksLabel(Review(request)))
        assertEquals("Not run", checksLabel(Review(request.copy(checks = null), emptyList())))
        assertEquals("failure", checksLabel(Review(request, listOf(Check("a", "completed", "failure", null, null)))))
    }

    @Test
    fun the_session_worktree_is_the_listed_one_else_the_deepest_root() {
        val projects = """
            [{"id": "p", "root": "/work", "name": "work", "sessions": [], "worktrees": [
              {"id": "main", "root": "/work", "branch": "main", "main": true, "sessions": []},
              {"id": "feature", "root": "/work/.worktrees/feature", "branch": "feature", "main": false, "sessions": [{"id": "$SESSION"}]}
            ]},
            {"id": "notes", "root": "/notes", "name": "notes", "sessions": [], "worktrees": null}]
        """.trimIndent()
        val trees = parseWorktrees(projects)

        assertEquals("feature", selectWorktree(trees, SESSION, null)?.id)
        assertEquals("feature", selectWorktree(trees, OTHER_SESSION, "/work/.worktrees/feature/src")?.id)
        assertEquals("main", selectWorktree(trees, OTHER_SESSION, "/work/src")?.id)
        assertTrue(selectWorktree(trees, OTHER_SESSION, "/notes")!!.folder)
        assertNull(selectWorktree(trees, OTHER_SESSION, "/workshop"))
    }

    @Test
    fun session_commits_keep_only_this_sessions_commits() {
        val overview = """
            {"commits": [
              {"project": "p", "worktree": "w", "branch": "main", "id": "$HEAD", "summary": "Mine", "author": "A", "time": 1,
               "origin": {"session": "$SESSION", "title": "t", "cwd": "/w"}},
              {"project": "p", "worktree": "w", "branch": "main", "id": "$PARENT", "summary": "Theirs", "author": "A", "time": 2,
               "origin": {"session": "$OTHER_SESSION", "title": "t", "cwd": "/w"}},
              {"project": "p", "worktree": "w", "branch": "main", "id": "c", "summary": "Unknown", "author": "A", "time": 3, "origin": null}
            ], "cards": []}
        """.trimIndent()

        assertEquals(listOf(SessionCommit(HEAD, "Mine", 1)), parseSessionCommits(overview, SESSION))
    }

    @Test
    fun status_and_refs_read_the_checkout() {
        val status = parseStatus(
            """{"branch": "dev", "remote": {"host": "github.com", "path": "o/r"}, "conflicts": [], "staged": [{"path": "a", "status": "M"}],
               "unstaged": [], "untracked": [{"path": "b", "status": "A"}], "truncated": false, "operation": null}""",
        )
        val refs = parseRefs(
            """{"branches": [{"name": "dev", "target": "$HEAD"}], "remotes": [], "tags": [], "current": "dev",
               "upstream": null, "remote_names": ["origin"]}""",
        )

        assertTrue(status.dirty)
        assertEquals("github.com" to "o/r", status.remote)
        assertEquals(listOf("a"), status.groups.getValue("staged").map { it.path })
        assertEquals(HEAD, refs.branches[refs.current])
        assertEquals(listOf("origin"), refs.remoteNames)
    }

    @Test
    fun saved_pages_restore_as_they_were() {
        val pages = listOf(
            CommitPage(HEAD),
            RangePage("Outgoing changes", PARENT, HEAD),
            DiffPage(DiffQuery("b.rs", "a.rs", "staged"), "$HEAD, uncommitted, staged", uncommitted = true, head = HEAD, branch = "dev"),
            DiffPage(DiffQuery("c.rs", null, "range", revision = HEAD, base = PARENT), "range"),
        )

        assertEquals(pages, pages.map { decodePage(it.encode()) })
    }

    @Test
    fun diff_queries_send_only_the_fields_they_hold() {
        assertEquals(
            listOf("path" to "a b.rs", "target" to "commit", "revision" to HEAD),
            DiffQuery.commit(ChangedFile("a b.rs", null, "M", null), HEAD).parameters(),
        )
    }
}
