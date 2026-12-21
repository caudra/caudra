package ai.caudra.push

import androidx.biometric.BiometricPrompt
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Base64

class AnswerTest {
  @Test fun pairingProofIsBoundToNonceAndOrigin() {
    val decoder = Base64.getUrlDecoder()
    val key = decoder.decode("LaWmasF9pRmqPesYucuPqsdaDdHujKyWS43CiPTscb8")
    val proof = decoder.decode("VSnaIG1MzXN8nTFFzEk0vDE7jWrb5tXdF7Mpfd3f8Zk")
    val origin = "http://192.168.1.20:22837"
    fun proves(at: String, nonce: Byte) = provesOrigin(key, "gYja-j5OURPp6xatEzXR4Q", at, ByteArray(32) { nonce }, proof)
    assertTrue(proves(origin, 9))
    assertTrue(!proves(origin, 8))
    assertTrue(!proves("https://other.example", 9))
  }

  @Test fun incompleteCommandOnlyOffersDeny() {
    val detail = alertDetail(JSONObject("""{"permission":{"tool":"shell","command":"pwd…","request":"r","allow":false}}"""))
    assertEquals(listOf(AnswerAction("Deny", "r", "deny")), detail.actions)
  }

  @Test fun permissionEvidenceIsNotMarkdown() {
    val detail = alertDetail(JSONObject("""{"body":"Review","permission":{"tool":"shell","command":"echo **/*.kt `[x](y)`","scope":"**here**","request":"r"}}"""))
    assertEquals("Review\nshell: echo **/*.kt `[x](y)`\nScope: **here**", detail.spans.single().text)
  }

  @Test fun questionFormatsProseButKeepsTheOfferedLabelsAndIndices() {
    val detail = alertDetail(JSONObject("""{"question":{"text":"**Where?**","request":"r","select":true,"options":[{"label":"Here"},{"label":"`There`","description":"Use *this*"}]}}"""))
    assertEquals(AnswerAction("`There`", "r", "option", 1), detail.actions.last())
    assertEquals("Where?\nHere\n`There`: Use this", detail.spans.joinToString("") { it.text })
    assertEquals("**Where?**\nHere\n`There`: Use *this*", detail.confirmation)
  }

  @Test fun onlyDeviceCredentialSendsAndConflictIsNotSuccess() {
    var sends = 0
    for (type in listOf(BiometricPrompt.AUTHENTICATION_RESULT_TYPE_UNKNOWN, BiometricPrompt.AUTHENTICATION_RESULT_TYPE_BIOMETRIC)) credentialAnswer(type) { sends++ }
    assertEquals(0, sends)
    credentialAnswer(BiometricPrompt.AUTHENTICATION_RESULT_TYPE_DEVICE_CREDENTIAL) { sends++ }
    assertEquals(1, sends)
    assertEquals("This request changed or ended. Open the session to answer it.", answerResult(409))
  }

  @Test fun planAlertOnlyOpensTheSession() {
    val detail = alertDetail(JSONObject("""{"title":"Refactor","body":"Plan ready for review","url":"caudra://n/self/s/s"}"""))
    assertEquals(AlertDetail("Plan ready for review"), detail)
  }

  @Test fun fourOptionsOfferNoPartialSetOfButtons() {
    val detail = alertDetail(JSONObject("""{"question":{"text":"Where?","request":"r","select":true,"options":[{"label":"A"},{"label":"B"},{"label":"C"},{"label":"D"}]}}"""))
    assertTrue(detail.actions.isEmpty())
    assertTrue(detail.confirmation.endsWith("D"))
  }
}
