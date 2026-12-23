package ai.caudra.android.computers

import java.math.BigDecimal
import java.math.RoundingMode

private const val MICRO_DIGITS = 6
private const val MICROS = 1_000_000L
private const val TURN_COST = 2 * MICROS
private const val DAILY_COST = 10 * MICROS
private const val DAILY_TURNS = 5
private const val TURN_TOKENS = 2_000_000L
private const val TURN_ATTEMPTS = 64L
private const val DAILY_ATTEMPTS = 500L
private const val TURN_CONCURRENT = 1L
private const val DAILY_CONCURRENT = 4L
private const val REQUESTS_OF_ROOM = 2
/** The largest whole number the web and the hub agree on. */
private const val MAX_WHOLE = (1L shl 53) - 1
private val halfMicro = BigDecimal("0.5")
internal const val MAX_MODELS = 16

internal enum class LimitField { Cost, Tokens, Attempts, Concurrent }

/** The limits for one turn or one day, as typed. */
internal data class QuotaDraft(val cost: String, val tokens: String, val attempts: String, val concurrent: String) {
    operator fun get(field: LimitField) = when (field) {
        LimitField.Cost -> cost
        LimitField.Tokens -> tokens
        LimitField.Attempts -> attempts
        LimitField.Concurrent -> concurrent
    }

    fun with(field: LimitField, value: String) = when (field) {
        LimitField.Cost -> copy(cost = value)
        LimitField.Tokens -> copy(tokens = value)
        LimitField.Attempts -> copy(attempts = value)
        LimitField.Concurrent -> copy(concurrent = value)
    }

    fun amount(field: LimitField): Long? = if (field == LimitField.Cost) micros(cost) else whole(this[field])

    fun quota(): Quota? {
        val requests = amount(LimitField.Attempts) ?: return null
        return Quota(
            Amounts(amount(LimitField.Tokens) ?: return null, amount(LimitField.Cost) ?: return null),
            requests, minOf(amount(LimitField.Concurrent) ?: return null, requests),
        )
    }
}

internal data class AccessDraft(
    val chosen: Set<ModelKey>, val parent: QuotaDraft, val daily: QuotaDraft, val initiation: Initiation, val retention: Retention,
)

private fun draft(quota: Quota) = QuotaDraft(
    BigDecimal.valueOf(quota.maximum.costMicros, MICRO_DIGITS).stripTrailingZeros().toPlainString(),
    "${quota.maximum.tokens}", "${quota.attempts}", "${quota.concurrent}",
)

private fun whole(text: String): Long? = text.trim().toLongOrNull()?.takeIf { it in 1..MAX_WHOLE }

private fun micros(text: String): Long? {
    val value = text.trim().toBigDecimalOrNull()?.scaleByPowerOfTen(MICRO_DIGITS) ?: return null
    if (value < halfMicro || value > MAX_WHOLE.toBigDecimal()) return null
    return value.setScale(0, RoundingMode.HALF_UP).toLong()
}

/** Limits for one turn and for one day that leave room for the largest request any of `choices` may make. */
internal fun suggestedLimits(choices: List<ModelChoice>): Pair<Quota, Quota> {
    val cost = maxOf(TURN_COST, REQUESTS_OF_ROOM * (choices.maxOfOrNull { it.maximum.costMicros } ?: 0))
    val tokens = maxOf(TURN_TOKENS, REQUESTS_OF_ROOM * (choices.maxOfOrNull { it.maximum.tokens } ?: 0))
    return Quota(Amounts(tokens, cost), TURN_ATTEMPTS, TURN_CONCURRENT) to
        Quota(Amounts(DAILY_TURNS * tokens, maxOf(DAILY_COST, DAILY_TURNS * cost)), DAILY_ATTEMPTS, DAILY_CONCURRENT)
}

/** The form as it opens: what is allowed now, else suggested limits and no model chosen. */
internal fun accessDraft(funding: Funding, choices: List<ModelChoice>): AccessDraft {
    val access = funding.access
    val (parent, daily) = access?.let { it.parent to it.daily } ?: suggestedLimits(choices)
    return AccessDraft(
        access?.models?.map { it.key }.orEmpty().toSet(), draft(parent), draft(daily),
        access?.initiation ?: funding.defaultInitiation, access?.retention ?: funding.defaultRetention,
    )
}

/** What is wrong with each limit for one turn, then for one day. */
internal fun limitProblems(draft: AccessDraft): Pair<Map<LimitField, String>, Map<LimitField, String>> {
    val turn = mutableMapOf<LimitField, String>()
    val day = mutableMapOf<LimitField, String>()
    for (field in LimitField.entries) {
        val invalid = if (field == LimitField.Cost) COST_INVALID else LIMIT_INVALID
        val one = draft.parent.amount(field)
        val whole = draft.daily.amount(field)
        if (one == null) turn[field] = invalid
        if (whole == null) day[field] = invalid
        if (one != null && whole != null && one > whole) turn[field] = LIMIT_OVER_DAY
    }
    return turn to day
}

/** What the form asks the hub to allow, null while a limit is wrong or no model is chosen. A model allowed before that
 * the hub no longer offers is dropped, and one it still offers keeps its output cap. */
internal fun accessOf(draft: AccessDraft, choices: List<ModelChoice>, before: ModelAccess?): ModelAccess? {
    val chosen = choices.filter { it.key in draft.chosen }
    if (chosen.size !in 1..MAX_MODELS || limitProblems(draft).first.isNotEmpty()) return null
    val caps = before?.models.orEmpty().associate { it.key to it.outputCap }
    return ModelAccess(
        draft.initiation, draft.retention, chosen.map { ModelSelection(it.key, caps[it.key] ?: it.outputCap) },
        daily = draft.daily.quota() ?: return null, parent = draft.parent.quota() ?: return null,
    )
}

/** `text` as the hub takes a folder, "." for the workspace itself, null when it leaves the workspace. */
internal fun folderOf(text: String): String? {
    val folder = text.trim().removePrefix("./").removeSuffix("/")
    if (folder.isEmpty() || folder == ".") return "."
    if ('\\' in folder || folder.any(Char::isISOControl)) return null
    return folder.takeIf { it.split('/').none { part -> part.isEmpty() || part == "." || part == ".." } }
}
