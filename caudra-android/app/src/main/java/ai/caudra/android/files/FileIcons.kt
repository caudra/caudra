package ai.caudra.android.files

import ai.caudra.android.review.isDark
import android.content.res.AssetManager
import android.graphics.BitmapFactory
import android.util.LruCache
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject

private const val CACHE_SIZE = 96

internal class FileIcons(private val assets: AssetManager) {
    private val cache = LruCache<Int, ImageBitmap>(CACHE_SIZE)
    private val index by lazy { assets.open("file-icons/index.json").bufferedReader().use { JSONObject(it.readText()) } }

    fun resolve(name: String, directory: Boolean, expanded: Boolean, dark: Boolean): Int {
        val key = name.lowercase()
        val pair = if (directory) {
            index.getJSONObject(if (expanded) "expanded" else "folders").optJSONArray(key)
                ?: index.getJSONArray(if (expanded) "open" else "folder")
        } else {
            val extensions = index.getJSONObject("extensions")
            index.getJSONObject("names").optJSONArray(key)
                ?: key.indices.firstNotNullOfOrNull { if (key[it] == '.') extensions.optJSONArray(key.substring(it + 1)) else null }
                ?: index.getJSONArray("file")
        }
        return pair.getInt(if (dark) 0 else 1)
    }

    fun bitmap(id: Int) = cache.get(id) ?: assets.open("file-icons/$id.png").use {
        BitmapFactory.decodeStream(it).asImageBitmap().also { bitmap -> cache.put(id, bitmap) }
    }
}

@Composable
internal fun FileIcon(icons: FileIcons, name: String, directory: Boolean, expanded: Boolean = false) {
    val dark = MaterialTheme.colorScheme.surface.isDark()
    val image by produceState<ImageBitmap?>(null, icons, name, directory, expanded, dark) {
        value = withContext(Dispatchers.IO) { icons.bitmap(icons.resolve(name, directory, expanded, dark)) }
    }
    val bitmap = image
    if (bitmap == null) Icon(if (directory) Icons.Rounded.Folder else Icons.Rounded.Description, null)
    else Image(bitmap, null, Modifier.size(24.dp))
}
