package ai.caudra.android.notifications

import ai.caudra.android.LockLifecycle
import ai.caudra.android.PhonePreferences
import ai.caudra.android.network.PairingVault
import ai.caudra.push.registerCategories
import android.app.Application
import android.app.NotificationManager
import android.os.Build
import java.io.File

private const val OLD_TRACKERS = "trackers.v1"

class TrackerApplication : Application() {
    internal val phone by lazy { PhonePreferences(this) }
    internal val vault by lazy { PairingVault(this) }
    internal val protection by lazy { LockLifecycle(vault) }

    override fun onCreate() {
        super.onCreate()
        File(noBackupFilesDir, OLD_TRACKERS).delete()
        if (Build.VERSION.SDK_INT >= 26) getSystemService(NotificationManager::class.java).registerCategories()
    }
}
