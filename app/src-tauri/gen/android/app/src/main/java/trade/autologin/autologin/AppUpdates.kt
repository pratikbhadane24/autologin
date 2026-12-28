package trade.autologin.autologin

import android.app.Activity
import android.app.PendingIntent
import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.net.ConnectivityManager
import android.os.Build
import androidx.core.content.IntentCompat
import androidx.core.content.pm.PackageInfoCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.ProcessLifecycleOwner
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File
import kotlin.concurrent.thread

/**
 * Installs an APK that Rust downloaded (app/phone_update.rs) over this app.
 * Android itself refuses an APK that isn't signed with the same key, is for
 * another app, or is older, so a tampered download can't be installed.
 *
 * Installing closes the app. "Install now" does it straight away; otherwise a
 * job waits until the phone is idle, which also avoids interrupting someone
 * who only switched to another app to copy a code.
 */
object AppUpdates {
  private const val PREFS = "app_updates"
  private const val KEY_APK = "apk"
  private const val JOB_ID = 846
  /** Don't update this close to a daily login, before or after. */
  private const val QUIET_AROUND_LOGIN_MS = 30 * 60 * 1000L

  /** Told how an install the user started ended (it can't report success: the app is replaced). */
  @Volatile private var onEnded: ((String) -> Unit)? = null

  /** The user allowed AutoLogin as a source of app installs. */
  fun allowed(context: Context): Boolean =
    Build.VERSION.SDK_INT < Build.VERSION_CODES.O || context.packageManager.canRequestPackageInstalls()

  /** Android 12+ lets an app update itself without a confirmation. */
  fun canBeSilent(): Boolean = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S

  fun schedule(context: Context, apk: String) {
    prefs(context).edit().putString(KEY_APK, apk).commit()
    val job = JobInfo.Builder(JOB_ID, ComponentName(context, UpdateJob::class.java))
      .setRequiresDeviceIdle(true)
      .setPersisted(true)
      .build()
    context.getSystemService(JobScheduler::class.java).schedule(job)
  }

  fun cancel(context: Context) {
    prefs(context).edit().remove(KEY_APK).commit()
    context.getSystemService(JobScheduler::class.java).cancel(JOB_ID)
  }

  /** The scheduled APK, if it's still there and newer than this app. */
  fun scheduledApk(context: Context): File? {
    val file = File(prefs(context).getString(KEY_APK, null) ?: return null)
    val packages = context.packageManager
    val offered = packages.getPackageArchiveInfo(file.path, 0) ?: return null
    val installed = packages.getPackageInfo(context.packageName, 0)
    val newer = PackageInfoCompat.getLongVersionCode(offered) > PackageInfoCompat.getLongVersionCode(installed)
    return file.takeIf { newer && offered.packageName == context.packageName }
  }

  fun goodMoment(context: Context): Boolean =
    !ProcessLifecycleOwner.get().lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED) &&
      !LoginAlarms.isRunNear(context, QUIET_AROUND_LOGIN_MS)

  fun installForUser(context: Context, apk: File, ended: (String) -> Unit) {
    onEnded?.invoke("Another install was started.")
    onEnded = ended
    try {
      install(context, apk, byUser = true)
    } catch (e: Exception) {
      finish(e.message ?: "The update couldn't be opened.")
    }
  }

  /** Hands the APK to Android. Slow (copies the file): not for the main thread. */
  fun install(context: Context, apk: File, byUser: Boolean) {
    val installer = context.packageManager.packageInstaller
    val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
    params.setAppPackageName(context.packageName)
    params.setSize(apk.length())
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
      params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
    }
    val id = installer.createSession(params)
    try {
      installer.openSession(id).use { session ->
        session.openWrite("autologin.apk", 0, apk.length()).use { out ->
          apk.inputStream().use { it.copyTo(out) }
          session.fsync(out)
        }
        val result = Intent(context, InstallResultReceiver::class.java)
          .putExtra(InstallResultReceiver.EXTRA_BY_USER, byUser)
        // Mutable: Android adds the result to it. Explicit, so only we get it.
        val mutable = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) PendingIntent.FLAG_MUTABLE else 0
        val sender = PendingIntent.getBroadcast(context, id, result, mutable or PendingIntent.FLAG_UPDATE_CURRENT)
        session.commit(sender.intentSender)
      }
    } catch (e: Exception) {
      try {
        installer.abandonSession(id)
      } catch (_: Exception) {
        // Already gone.
      }
      throw e
    }
  }

  fun finish(message: String) {
    val ended = onEnded
    onEnded = null
    ended?.invoke(message)
  }

  private fun prefs(context: Context) = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
}

/** Runs when the phone is idle; tries again later if it's a bad moment. */
class UpdateJob : JobService() {
  override fun onStartJob(params: JobParameters): Boolean {
    if (!AppUpdates.allowed(this) || !AppUpdates.canBeSilent()) return false
    if (!AppUpdates.goodMoment(this)) {
      jobFinished(params, true)
      return true
    }
    thread(name = "app-update") {
      val retry = try {
        AppUpdates.scheduledApk(this)?.let { AppUpdates.install(this, it, byUser = false) }
        false
      } catch (_: Exception) {
        true
      }
      jobFinished(params, retry)
    }
    return true
  }

  override fun onStopJob(params: JobParameters): Boolean = true
}

class InstallResultReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    val byUser = intent.getBooleanExtra(EXTRA_BY_USER, false)
    val status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)
    when (status) {
      PackageInstaller.STATUS_SUCCESS -> return
      PackageInstaller.STATUS_PENDING_USER_ACTION -> {
        val confirm = IntentCompat.getParcelableExtra(intent, Intent.EXTRA_INTENT, Intent::class.java)
        if (byUser && confirm != null) {
          try {
            context.startActivity(confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
          } catch (e: Exception) {
            AppUpdates.finish("Android couldn't show the install screen.")
          }
        } else {
          // Android wants a tap after all: leave it to "Install now".
          val id = intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, -1)
          try {
            context.packageManager.packageInstaller.abandonSession(id)
          } catch (_: Exception) {
            // Already gone.
          }
        }
      }
      PackageInstaller.STATUS_FAILURE_ABORTED -> if (byUser) AppUpdates.finish("The install was cancelled.")
      else -> if (byUser) {
        val detail = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE)
        AppUpdates.finish("Android refused the update (${detail ?: "code $status"}).")
      }
    }
  }

  companion object {
    const val EXTRA_BY_USER = "trade.autologin.autologin.UPDATE_BY_USER"
  }
}

@InvokeArg
class ApkArgs {
  lateinit var path: String
}

/** Rust's side of phone updates (app/phone_update.rs). */
@TauriPlugin
class AppUpdatePlugin(private val activity: Activity) : Plugin(activity) {
  @Command
  fun isMetered(invoke: Invoke) {
    val metered = activity.getSystemService(ConnectivityManager::class.java).isActiveNetworkMetered
    invoke.resolve(JSObject().put("value", metered))
  }

  @Command
  fun scheduleInstall(invoke: Invoke) {
    AppUpdates.schedule(activity.applicationContext, invoke.parseArgs(ApkArgs::class.java).path)
    invoke.resolve()
  }

  @Command
  fun cancelInstall(invoke: Invoke) {
    AppUpdates.cancel(activity.applicationContext)
    invoke.resolve()
  }

  /** Answers only if the install didn't happen: success replaces the app. */
  @Command
  fun installNow(invoke: Invoke) {
    val apk = File(invoke.parseArgs(ApkArgs::class.java).path)
    thread(name = "app-update") {
      AppUpdates.installForUser(activity.applicationContext, apk) { invoke.reject(it) }
    }
  }
}
