package ai.caudra.push

import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.ComponentName
import android.content.Context
import android.util.Log
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

private const val TAG = "CaudraPush"
private const val MISSED_PATH = "/api/devices/self/push/missed"
private const val SOON_JOB = 0x0CA7_0001
private const val PERIODIC_JOB = 0x0CA7_0002
private const val SOON_DELAY_MS = 5_000L
private const val PERIODIC_MINUTES = 15L
private val OLDER_SERVER = setOf(404, 405)

internal object CatchUp {
  /**
   * Fetches what server `instance` sent this phone since the ledger's cursor and posts what still matters. A ledger
   * without a cursor starts from the server's newest alert. Needs the server's answer binding: a paired HTTPS origin.
   */
  fun run(context: Context, instance: String) {
    val floor = AlertStore(context).ledger(instance).floor
    val reply = deviceCall(context, instance, MISSED_PATH, floor?.let { "after=$it" }) ?: return
    when {
      reply.status in OLDER_SERVER -> return
      reply.status != 200 -> Log.w(TAG, "catch-up status=${reply.status}")
      floor == null -> PushNotifications.seen(context, instance, parseMissed(reply.body).cursor)
      else -> PushNotifications.catchUp(context, instance, parseMissed(reply.body))
    }
  }
}

/** Catches up on every server with push on: soon after a push arrives, and every 15 minutes while any server sends push. */
class CatchUpJob : JobService() {
  override fun onStartJob(params: JobParameters): Boolean {
    thread {
      for (instance in PushStore(this).allowedInstances()) {
        runCatching { CatchUp.run(this, instance) }.onFailure { Log.w(TAG, "could not catch up on missed alerts", it) }
      }
      jobFinished(params, false)
    }
    return true
  }

  override fun onStopJob(params: JobParameters): Boolean = params.jobId == SOON_JOB

  companion object {
    private fun component(context: Context) = ComponentName(context, CatchUpJob::class.java)

    /** Catches up once the phone is online, a few seconds after the last push, so a replayed burst lands first. */
    fun soon(context: Context) {
      val job = JobInfo.Builder(SOON_JOB, component(context))
        .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
        .setMinimumLatency(SOON_DELAY_MS)
        .build()
      context.getSystemService(JobScheduler::class.java).schedule(job)
    }

    /** Schedules the periodic catch-up while any server sends push, kept across reboots, and cancels it once none does. */
    fun periodic(context: Context) {
      val scheduler = context.getSystemService(JobScheduler::class.java)
      if (PushStore(context).allowedInstances().isEmpty()) {
        scheduler.cancel(PERIODIC_JOB)
        scheduler.cancel(SOON_JOB)
        return
      }
      if (scheduler.getPendingJob(PERIODIC_JOB) != null) return
      val job = JobInfo.Builder(PERIODIC_JOB, component(context))
        .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
        .setPeriodic(TimeUnit.MINUTES.toMillis(PERIODIC_MINUTES))
        .setPersisted(true)
        .build()
      scheduler.schedule(job)
    }
  }
}
