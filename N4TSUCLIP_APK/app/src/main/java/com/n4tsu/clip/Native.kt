package com.n4tsu.clip

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.Build
import android.os.PersistableBundle
import android.provider.OpenableColumns
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import android.webkit.MimeTypeMap
import androidx.core.content.FileProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

internal object Native {
    init {
        System.loadLibrary("n4tsuclip_android")
    }

    external fun start(path: String, name: String, key: ByteArray, lanAllowed: Boolean): String
    external fun request(command: String): String
    external fun thumbnail(row: Long): ByteArray
    external fun update(folder: String): String
}

internal suspend fun call(operation: String, vararg values: Pair<String, Any?>): JSONObject =
    withContext(Dispatchers.IO) {
        val command = JSONObject().put("op", operation)
        for ((name, value) in values) command.put(name, value ?: JSONObject.NULL)
        parseReply(Native.request(command.toString()))
    }

internal fun parseReply(reply: String): JSONObject = JSONObject(reply).also {
    it.optionalString("error")?.let { message -> error(message) }
}

internal fun JSONObject.optionalString(name: String): String? = if (isNull(name)) null else getString(name)

internal fun JSONObject.entries(name: String): List<JSONObject> {
    val array = optJSONArray(name) ?: return emptyList()
    return List(array.length()) { array.getJSONObject(it) }
}

internal fun JSONObject.reactions(): List<Pair<String, String>> {
    val array = optJSONArray("reactions") ?: JSONArray()
    return List(array.length()) { index ->
        val reaction = array.getJSONArray(index)
        reaction.getString(0) to reaction.getString(1)
    }
}

internal data class DraftFile(val file: File, val name: String)
internal data class NewClip(val text: String?, val image: Uri?)

internal class DeviceFiles(private val context: Context) {
    val clipboard = context.getSystemService(ClipboardManager::class.java)
    private val staged = File(context.cacheDir, "staging")
    private val shared = File(context.cacheDir, "clipboard")

    suspend fun start(lanAllowed: Boolean) = withContext(Dispatchers.IO) {
        val profile = File(context.noBackupFilesDir, "profile")
        val key = cacheKey(context, File(profile, "n4tsuclip.sqlite3").length() > 0)
        try {
            parseReply(Native.start(profile.absolutePath, "N4TSUCLIP Android", key, lanAllowed))
        } finally {
            key.fill(0)
        }
        val cutoff = System.currentTimeMillis() - 24 * 60 * 60 * 1000
        for (folder in listOf(staged, shared)) {
            folder.listFiles()?.filter { it.lastModified() < cutoff }?.forEach { it.delete() }
        }
    }

    fun revision(fallback: Int): Long {
        val description = clipboard.primaryClipDescription ?: return 0
        return if (Build.VERSION.SDK_INT >= 26) description.timestamp else fallback.toLong() + 1
    }

    fun readClipboard(imagesOnly: Boolean): NewClip? {
        val description = clipboard.primaryClipDescription ?: return null
        if (description.extras?.getBoolean(OWN_CLIP) == true ||
            description.extras?.getBoolean(SENSITIVE) == true
        ) return null
        val image = description.hasMimeType("image/*")
        if (!image && (imagesOnly || !description.hasMimeType("text/*"))) return null
        val clip = clipboard.primaryClip ?: return null
        if (clip.itemCount != 1) return null
        val extras = clip.description.extras
        if (extras?.getBoolean(OWN_CLIP) == true || extras?.getBoolean(SENSITIVE) == true) return null
        val item = clip.getItemAt(0)
        return if (image) item.uri?.takeIf { it.scheme == "content" }?.let { NewClip(null, it) }
        else item.text?.toString()?.takeIf { it.isNotEmpty() }?.let { NewClip(it, null) }
    }

    fun clipboardImageName(uri: Uri): String {
        val extension = MimeTypeMap.getSingleton().getExtensionFromMimeType(context.contentResolver.getType(uri))
        return if (extension == null) "clipboard-image" else "clipboard-image.$extension"
    }

    suspend fun stage(uri: Uri, name: String? = null): DraftFile = withContext(Dispatchers.IO) {
        val label = name ?: context.contentResolver.query(
            uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null,
        )?.use { if (it.moveToFirst()) it.getString(0) else null } ?: "Attachment"
        staged.mkdirs()
        val file = File.createTempFile("draft-", null, staged)
        try {
            val input = checkNotNull(context.contentResolver.openInputStream(uri)) { "Cannot open attachment" }
            input.use { source ->
                file.outputStream().use { output ->
                    val buffer = ByteArray(64 * 1024)
                    var total = 0L
                    while (true) {
                        val read = source.read(buffer)
                        if (read < 0) break
                        total += read
                        check(total <= MAX_FILE_BYTES) { "Files are limited to 64 MiB" }
                        output.write(buffer, 0, read)
                    }
                }
            }
            DraftFile(file, label)
        } catch (failure: Throwable) {
            file.delete()
            throw failure
        }
    }

    suspend fun copyItem(row: Long, image: Boolean, canWrite: () -> Boolean): Boolean {
        val clip = if (image) {
            withContext(Dispatchers.IO) {
                shared.mkdirs()
                val file = File.createTempFile("clip-", ".png", shared)
                try {
                    call("export", "row" to row, "path" to file.absolutePath, "png" to true)
                    val uri = FileProvider.getUriForFile(context, "${context.packageName}.clipboard", file)
                    ClipData.newUri(context.contentResolver, "N4TSUCLIP image", uri)
                } catch (failure: Throwable) {
                    file.delete()
                    throw failure
                }
            }
        } else {
            val text = call("read_text", "row" to row).getString("text")
            ClipData.newPlainText("N4TSUCLIP text", text)
        }
        if (!canWrite()) return false
        writeClip(clip, true)
        return true
    }

    fun copyAddress(address: String) = writeClip(ClipData.newPlainText("N4TSUCLIP address", address), false)

    fun copyInvite(invite: String) = writeClip(ClipData.newPlainText("N4TSUCLIP invite", invite), true)

    private fun writeClip(clip: ClipData, sensitive: Boolean) {
        clip.description.extras = PersistableBundle().apply {
            putBoolean(OWN_CLIP, true)
            if (sensitive) putBoolean(SENSITIVE, true)
        }
        clipboard.setPrimaryClip(clip)
    }

    suspend fun export(row: Long, uri: Uri) = withContext(Dispatchers.IO) {
        staged.mkdirs()
        val file = File.createTempFile("download-", null, staged)
        try {
            call("export", "row" to row, "path" to file.absolutePath, "png" to false)
            val output = checkNotNull(context.contentResolver.openOutputStream(uri, "wt")) { "Cannot save attachment" }
            output.use { file.inputStream().use { input -> input.copyTo(it) } }
        } finally {
            file.delete()
        }
    }

    private companion object {
        const val OWN_CLIP = "com.n4tsu.clip.origin"
        const val SENSITIVE = "android.content.extra.IS_SENSITIVE"
        const val MAX_FILE_BYTES = 64L * 1024 * 1024
    }
}

internal fun draftThumbnail(file: File) = BitmapFactory.Options().let { options ->
    options.inJustDecodeBounds = true
    BitmapFactory.decodeFile(file.absolutePath, options)
    val width = options.outWidth
    val height = options.outHeight
    if (width !in 1..8192 || height !in 1..8192 || width.toLong() * height > 12_000_000) {
        null
    } else {
        options.inJustDecodeBounds = false
        options.inSampleSize = 1
        while (maxOf(width, height) / options.inSampleSize > 720) options.inSampleSize *= 2
        BitmapFactory.decodeFile(file.absolutePath, options)
    }
}

private const val CACHE_KEY = "n4tsuclip.database"

@Synchronized
private fun cacheKey(context: Context, existingProfile: Boolean): ByteArray {
    val prefs = context.getSharedPreferences("database-key", Context.MODE_PRIVATE)
    val saved = prefs.getString("wrapped", null)
    val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
    val cipher = Cipher.getInstance("AES/GCM/NoPadding")
    val key = store.getKey(CACHE_KEY, null) as? SecretKey
    if (saved != null) {
        checkNotNull(key) { "The Android Keystore key is unavailable" }
        val wrapped = Base64.decode(saved, Base64.NO_WRAP)
        check(wrapped.size == 60) { "The saved database key is invalid" }
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, wrapped, 0, 12))
        return cipher.doFinal(wrapped, 12, wrapped.size - 12)
    }
    check(!existingProfile) { "The saved database key is unavailable" }
    val wrappingKey = key ?: KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").run {
        init(KeyGenParameterSpec.Builder(CACHE_KEY, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setKeySize(256)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .build())
        generateKey()
    }
    val raw = ByteArray(32).also(SecureRandom()::nextBytes)
    try {
        cipher.init(Cipher.ENCRYPT_MODE, wrappingKey)
        val wrapped = Base64.encodeToString(cipher.iv + cipher.doFinal(raw), Base64.NO_WRAP)
        check(prefs.edit().putString("wrapped", wrapped).commit()) { "Could not save the database key" }
        return raw
    } catch (failure: Throwable) {
        raw.fill(0)
        throw failure
    }
}
