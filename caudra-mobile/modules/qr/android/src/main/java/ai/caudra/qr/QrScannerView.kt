package ai.caudra.qr

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import androidx.camera.core.CameraInfo
import androidx.camera.core.CameraSelector
import androidx.camera.core.CameraState
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.Observer
import com.google.zxing.BinaryBitmap
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import expo.modules.kotlin.AppContext
import expo.modules.kotlin.viewevent.EventDispatcher
import expo.modules.kotlin.views.ExpoView
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

private enum class ScannerState(val value: String) {
  STARTING("starting"), READY("ready"), PAUSED("paused"),
  PERMISSION_DENIED("permission-denied"), NO_CAMERA("no-camera"), ERROR("error")
}

/** One analyzer's pixel buffer, reused across frames of the same size. */
private class LuminanceFrame {
  private var bytes = ByteArray(0)

  fun sized(size: Int): ByteArray {
    if (bytes.size != size) bytes = ByteArray(size)
    return bytes
  }
}

class QrScannerView(context: Context, appContext: AppContext) : ExpoView(context, appContext) {
  override val shouldUseAndroidLayout = true
  private val onCode by EventDispatcher()
  private val onState by EventDispatcher()
  private val previewView = PreviewView(context).apply {
    implementationMode = PreviewView.ImplementationMode.COMPATIBLE
  }
  private val mainExecutor = ContextCompat.getMainExecutor(context)
  private var provider: ProcessCameraProvider? = null
  private var preview: Preview? = null
  private var analysis: ImageAnalysis? = null
  private var executor: ExecutorService? = null
  private var cameraInfo: CameraInfo? = null
  private var paused = false
  private var generation = 0
  private var lastText: String? = null
  private val cameraObserver = Observer<CameraState> { state ->
    when {
      state.error != null -> emitState(ScannerState.ERROR)
      state.type == CameraState.Type.OPEN -> emitState(ScannerState.READY)
    }
  }

  init {
    addView(previewView, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
  }

  fun setPaused(value: Boolean) {
    if (paused == value) return
    paused = value
    stopCamera()
    if (paused) emitState(ScannerState.PAUSED) else if (isAttachedToWindow) startCamera()
  }

  override fun onAttachedToWindow() {
    super.onAttachedToWindow()
    if (!paused) startCamera()
  }

  override fun onDetachedFromWindow() {
    stopCamera()
    super.onDetachedFromWindow()
  }

  private fun startCamera() {
    if (ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
      emitState(ScannerState.PERMISSION_DENIED)
      return
    }
    val owner = appContext.currentActivity as? LifecycleOwner
    if (owner == null) {
      emitState(ScannerState.ERROR)
      return
    }
    emitState(ScannerState.STARTING)
    val currentGeneration = ++generation
    val future = ProcessCameraProvider.getInstance(context)
    future.addListener({
      if (!isCurrent(currentGeneration)) return@addListener
      try {
        val cameraProvider = future.get()
        val selector = when {
          cameraProvider.hasCamera(CameraSelector.DEFAULT_BACK_CAMERA) -> CameraSelector.DEFAULT_BACK_CAMERA
          cameraProvider.hasCamera(CameraSelector.DEFAULT_FRONT_CAMERA) -> CameraSelector.DEFAULT_FRONT_CAMERA
          else -> {
            emitState(ScannerState.NO_CAMERA)
            return@addListener
          }
        }
        provider = cameraProvider
        val cameraPreview = Preview.Builder().build().also {
          it.setSurfaceProvider(previewView.surfaceProvider)
        }
        val imageAnalysis = ImageAnalysis.Builder()
          .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
          .build()
        val worker = Executors.newSingleThreadExecutor()
        val reader = QRCodeReader()
        val frame = LuminanceFrame()
        executor = worker
        preview = cameraPreview
        analysis = imageAnalysis
        imageAnalysis.setAnalyzer(worker) { image ->
          val text = decode(image, reader, frame)
          if (text != null) mainExecutor.execute {
            if (isCurrent(currentGeneration) && owner.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED) && text != lastText) {
              lastText = text
              onCode(mapOf("text" to text))
            }
          }
        }
        cameraInfo = cameraProvider.bindToLifecycle(owner, selector, cameraPreview, imageAnalysis).cameraInfo.also {
          it.cameraState.observe(owner, cameraObserver)
        }
      } catch (_: SecurityException) {
        stopCamera()
        emitState(ScannerState.PERMISSION_DENIED)
      } catch (_: Exception) {
        stopCamera()
        emitState(ScannerState.ERROR)
      }
    }, mainExecutor)
  }

  private fun stopCamera() {
    generation++
    cameraInfo?.cameraState?.removeObserver(cameraObserver)
    cameraInfo = null
    analysis?.clearAnalyzer()
    preview?.let { provider?.unbind(it) }
    analysis?.let { provider?.unbind(it) }
    preview = null
    analysis = null
    provider = null
    executor?.shutdown()
    executor = null
  }

  private fun isCurrent(value: Int) = value == generation && isAttachedToWindow && !paused

  private fun emitState(state: ScannerState) {
    onState(mapOf("state" to state.value))
  }

  private fun decode(image: ImageProxy, reader: QRCodeReader, frame: LuminanceFrame): String? {
    try {
      val plane = image.planes.first()
      val buffer = plane.buffer
      val offset = buffer.position()
      val luminance = frame.sized(image.width * image.height)
      for (row in 0 until image.height) {
        for (column in 0 until image.width) {
          luminance[row * image.width + column] = buffer.get(offset + row * plane.rowStride + column * plane.pixelStride)
        }
      }
      val source = PlanarYUVLuminanceSource(luminance, image.width, image.height, 0, 0, image.width, image.height, false)
      return reader.decode(BinaryBitmap(HybridBinarizer(source))).text
    } catch (_: ReaderException) {
      return null
    } finally {
      reader.reset()
      image.close()
    }
  }
}
