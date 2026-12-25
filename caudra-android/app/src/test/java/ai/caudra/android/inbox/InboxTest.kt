package ai.caudra.android.inbox

import ai.caudra.android.network.ServerError
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class InboxTest {
    private val held = Target.Held(17, "@build", "ci")
    private val mail = JSONObject("""{
        "text":"Complete message", "token":9007199254740993, "revision":"r2",
        "summary":{"reason":"External sender", "sender_name":"deploy", "external":true,
          "screening":{"kind":"flagged","details":["Possible instructions"]}}
    }""")
    private val commission = Target.Commission("request-7", false)
    private val request = JSONObject("""{
        "id":"request-7", "requester":"a", "assignee":"b", "state":"requested",
        "approval":"pending", "text":"Review the release", "revision":4
    }""")
    private val work = Target.Work("w/7", "workers", 0)
    private val detail = JSONObject("""{
        "item":{"name":"w/7","group":"workers","seq":10,"topic":"ci","state":"paused","changed":0},
        "reason":"Manual review", "attempts":[{"attempt":1,"outcome":"paused","detail":"Needs help"}]
    }""")
    private val trace = JSONObject("""{
        "message":{"sender":"deploy","topic":"ci","seq":10},"text":"Full publication",
        "work":[{"name":"w/7","group":"workers","state":"paused"}]
    }""")

    @Test fun inboxRetainsCursorsButNeverUsesHeldPreviews() {
        val page = parsePage(Queue.Inbox, JSONObject("""{
            "items":[{"kind":"held","row":17,"alias":"build","agent":"a","sender":{"text":"Preview","thread_topic":"ci"}},
              {"kind":"work_review","work":{"group":"g","name":"name"}},
              {"kind":"commission_failed","commission":$request}],
            "more":{"work_review":2}, "next":16, "paused":true
        }"""))
        assertEquals(held, page.entries[0].target)
        assertNull(page.entries[0].preview)
        assertNull(page.entries[1].target)
        assertEquals(commission.copy(dismissible = true), page.entries[2].target)
        assertEquals(2, page.more[Kind.WORK_REVIEW])
        assertEquals("16", page.next)
        assertTrue(page.paused)
        val history = parsePage(Queue.Commissions, JSONObject("""{"items":[$request],"next":"before/7"}"""))
        assertEquals(commission, history.entries.single().target)
        assertEquals("before%2F7", encode(requireNotNull(history.next)))
    }

    @Test fun approvalOnlyRoutesToTheNamedSessionAndTheVerifiedHub() {
        val node = "node_" + "0".repeat(26)
        val rows = parsePage(Queue.Inbox, JSONObject("""{"items":[
            {"kind":"approval","node":"$node","session":"s","block":"permission"},
            {"kind":"approval","session":"s","block":"question"},
            {"kind":"approval","node":"$node","session":"s"}
        ]}""")).entries
        val request = requireNotNull(rows.first().approval)
        assertNull(rows.first().target)
        assertEquals(Approval(node, "s", "permission"), request.onHub(null))
        assertEquals(request, request.onHub("other"))
        assertEquals(Approval("self", "s", "permission"), request.onHub(node))
        assertTrue(rows.drop(1).all { it.approval == null })
    }

    @Test fun aSpentBudgetNamesItsSpace() {
        val reason = "It has spent its budget"
        fun entry(budget: String) = parsePage(Queue.Inbox, JSONObject("""{"items":[
            {"kind":"budget","reason":"$reason","created_ms":1$budget}
        ]}""")).entries.single()
        fun spent(per: String) = entry(""","budget":{"space":"spc/1","name":"Acme/Release","usd":20.0,"per":"$per","next":"2026-12-25"}""")
        val daily = spent("day")
        assertEquals(Entry(Kind.BUDGET, "Acme/Release", null, reason, null, null, budget = SpentBudget("spc/1", "Continue tomorrow")), daily)
        assertEquals("/api/inbox/budget/spc%2F1/later", daily.budget?.path)
        assertEquals("Continue next week", spent("week").budget?.later)
        assertEquals("Continue next month", spent("month").budget?.later)
        assertNull(spent("year").budget)
        assertEquals(Entry(Kind.BUDGET, "Unknown space", null, reason, null, null), entry(""))
    }

    @Test fun heldDecisionUsesOnlyTheTokenAndRevisionOfTheFullReview() {
        val review = heldReview(held, mail)
        assertTrue(review.facts.any { "Possible instructions" in it.value })
        val choice = review.decision(Action.Release)
        assertEquals("/api/inbox/17/decision", choice.path)
        val body = requireNotNull(choice.body)
        assertEquals(9007199254740993L, body.getLong("token"))
        assertEquals("r2", body.getString("revision"))
        assertEquals("approve", body.getString("decision"))
        assertEquals("reject", review.decision(Action.RejectMail).body?.getString("decision"))
        assertThrows(IllegalArgumentException::class.java) { review.confirm(Action.Release, """{"result":"rejected"}""") }
        mail.getJSONObject("summary").put("approval_blocker", "Recipient offline")
        assertEquals(listOf(Action.RejectMail), heldReview(held, mail).actions)
    }

    @Test fun malformedEvidenceCannotProduceAnAction() {
        for ((key, value) in listOf("revision" to "", "token" to "12", "token" to 1.5, "text" to JSONObject.NULL)) {
            assertThrows(IllegalArgumentException::class.java) { heldReview(held, JSONObject(mail.toString()).put(key, value)) }
        }
        request.put("text", JSONObject.NULL)
        val unavailable = commissionReview(commission, request)
        assertTrue(unavailable.actions.isEmpty())
        assertThrows(IllegalArgumentException::class.java) { unavailable.decision(Action.Approve) }
        assertThrows(IllegalArgumentException::class.java) { commissionReview(commission.copy(id = "other"), request) }
    }

    @Test fun commissionDecisionsDependOnStateAndRequireAReason() {
        val review = commissionReview(commission, request)
        assertThrows(IllegalArgumentException::class.java) { review.decision(Action.Cancel, "  ") }
        val reject = review.decision(Action.Reject, "  Out of scope ")
        assertEquals("/api/commissions/request-7/reject", reject.path)
        assertEquals("Out of scope", reject.body?.getString("reason"))
        assertEquals(4, reject.body?.getInt("revision"))
        assertFalse(requireNotNull(review.decision(Action.Approve).body).has("reason"))
        val running = commissionReview(commission, request.put("state", "in_progress").put("approval", "approved"))
        assertThrows(IllegalArgumentException::class.java) { running.decision(Action.Approve) }
        assertTrue(requireNotNull(running.decision(Action.Guide, "Pause", true).body).getBoolean("interrupt"))
        val failed = commissionReview(commission.copy(dismissible = true), request.put("state", "failed"))
        assertEquals(listOf(Action.Dismiss), failed.actions)
        assertNull(failed.decision(Action.Dismiss).body)
    }

    @Test fun pausedWorkRequiresMatchingFullPublicationAndRevision() {
        val review = workReview(work, detail, trace)
        assertTrue(review.facts.any { it.value == "Full publication" })
        val retry = review.decision(Action.Retry)
        assertEquals("/api/inbox/work/w%2F7", retry.path)
        assertEquals(0L, retry.body?.getLong("revision"))
        assertEquals("retry", retry.body?.getString("action"))
        assertEquals("cancel", review.decision(Action.CancelWork).body?.getString("action"))
        assertThrows(IllegalArgumentException::class.java) { workReview(work.copy(revision = 1), detail, trace) }
        trace.getJSONArray("work").getJSONObject(0).put("state", "completed")
        assertThrows(IllegalArgumentException::class.java) { workReview(work, detail, trace) }
        assertTrue(ServerError(409, """{"reason":"stale_review"}""").failure().contains("changed"))
    }
}
