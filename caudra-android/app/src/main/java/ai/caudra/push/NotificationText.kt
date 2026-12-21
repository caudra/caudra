package ai.caudra.push

import ai.caudra.android.chat.Marks
import ai.caudra.android.chat.Span
import ai.caudra.android.chat.previewSpans
import android.graphics.Typeface
import android.text.Spanned
import android.text.style.StrikethroughSpan
import android.text.style.StyleSpan
import android.text.style.TypefaceSpan
import androidx.core.text.buildSpannedString

internal fun notificationPreview(source: String) = previewSpans(source).notificationText()

internal fun List<Span>.notificationText(): CharSequence {
  if (all { it.marks == Marks.None }) return joinToString("") { it.text }
  return buildSpannedString {
    for (span in this@notificationText) {
      val start = length
      append(span.text)
      fun apply(mark: Any) = setSpan(mark, start, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
      if (Marks.Bold in span.marks) apply(StyleSpan(Typeface.BOLD))
      if (Marks.Italic in span.marks) apply(StyleSpan(Typeface.ITALIC))
      if (Marks.Strike in span.marks) apply(StrikethroughSpan())
      if (Marks.Code in span.marks) apply(TypefaceSpan("monospace"))
    }
  }
}
