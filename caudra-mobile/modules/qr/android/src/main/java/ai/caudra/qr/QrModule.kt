package ai.caudra.qr

import android.Manifest
import android.content.pm.PackageManager
import expo.modules.interfaces.permissions.Permissions
import expo.modules.kotlin.Promise
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition

class QrModule : Module() {
  override fun definition() = ModuleDefinition {
    Name("CaudraQr")

    Function("hasCamera") {
      appContext.reactContext?.packageManager?.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY) == true
    }

    AsyncFunction("getCameraPermission") { promise: Promise ->
      Permissions.getPermissionsWithPermissionsManager(appContext.permissions, promise, Manifest.permission.CAMERA)
    }

    AsyncFunction("requestCameraPermission") { promise: Promise ->
      Permissions.askForPermissionsWithPermissionsManager(appContext.permissions, promise, Manifest.permission.CAMERA)
    }

    View(QrScannerView::class) {
      Events("onCode", "onState")
      Prop("paused") { view: QrScannerView, paused: Boolean -> view.setPaused(paused) }
    }
  }
}
