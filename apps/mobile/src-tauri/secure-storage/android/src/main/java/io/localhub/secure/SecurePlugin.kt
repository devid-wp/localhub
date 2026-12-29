package io.localhub.secure

import android.app.Activity
import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.pm.PackageManager
import android.os.Build
import android.os.PersistableBundle
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.text.InputFilter
import android.text.InputType
import android.util.AtomicFile
import android.view.View
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.webkit.WebView
import android.widget.EditText
import android.widget.FrameLayout
import androidx.activity.result.ActivityResult
import androidx.appcompat.app.AppCompatActivity
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import com.google.zxing.client.android.Intents
import com.journeyapps.barcodescanner.ScanOptions
import java.io.File
import java.io.FileNotFoundException
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

@TauriPlugin
class SecurePlugin(private val activity: Activity) : Plugin(activity) {
    private val alias = "localhub.viewer.v1"
    private val file = AtomicFile(File(activity.noBackupFilesDir, "viewer-v1"))
    private val ivLength = 12
    private val maxPayload = 80 * 1024
    private var webView: WebView? = null

    override fun load(webView: WebView) {
        this.webView = webView
        activity.runOnUiThread {
            val root = activity.findViewById<View>(android.R.id.content)
            val insetTypes = WindowInsetsCompat.Type.systemBars() or
                WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime()
            root.setBackgroundColor(0xff111115.toInt())
            WindowInsetsControllerCompat(activity.window, root).apply {
                isAppearanceLightStatusBars = false
                isAppearanceLightNavigationBars = false
            }
            ViewCompat.setOnApplyWindowInsetsListener(root) { view, insets ->
                val safe = insets.getInsets(insetTypes)
                view.setPadding(safe.left, safe.top, safe.right, safe.bottom)
                WindowInsetsCompat.Builder(insets).setInsets(insetTypes, Insets.NONE).build()
            }
            ViewCompat.requestApplyInsets(root)
        }
    }

    override fun onPause(activity: AppCompatActivity) {
        webView?.evaluateJavascript("window.dispatchEvent(new Event('localhub-pause'))", null)
    }

    override fun onResume(activity: AppCompatActivity) {
        webView?.evaluateJavascript("window.dispatchEvent(new Event('localhub-resume'))", null)
    }

    private val clipboardLimit = 64 * 1024

    private fun clipboardResult(invoke: Invoke, status: String, text: String? = null) {
        invoke.resolve(JSObject().apply {
            put("status", status)
            if (text != null) put("text", text)
        })
    }

    private fun withClipboard(invoke: Invoke, action: (ClipboardManager) -> Unit) {
        activity.runOnUiThread {
            if (!activity.hasWindowFocus() || activity.isFinishing || activity.isDestroyed) {
                clipboardResult(invoke, "foreground")
                return@runOnUiThread
            }
            try {
                val clipboard = activity.getSystemService(ClipboardManager::class.java)
                if (clipboard == null) clipboardResult(invoke, "unavailable")
                else action(clipboard)
            } catch (_: Exception) {
                clipboardResult(invoke, "unavailable")
            }
        }
    }

    @Command
    fun clipboardReady(invoke: Invoke) = withClipboard(invoke) {
        clipboardResult(invoke, "ready")
    }

    @Command
    fun clipboardRead(invoke: Invoke) = withClipboard(invoke) { clipboard ->
        val clip = clipboard.primaryClip
        val text = if (clip != null && clip.itemCount > 0 &&
            clip.description.hasMimeType("text/*")) clip.getItemAt(0).text?.toString() else null
        when {
            text == null -> clipboardResult(invoke, "unavailable")
            text.isEmpty() || text.length > clipboardLimit ||
                text.toByteArray(Charsets.UTF_8).size > clipboardLimit -> clipboardResult(invoke, "size")
            else -> clipboardResult(invoke, "captured", text)
        }
    }

    @Command
    fun clipboardWrite(invoke: Invoke) = withClipboard(invoke) { clipboard ->
        val text = invoke.getArgs().getString("text")
        if (text.isEmpty() || text.length > clipboardLimit ||
            text.toByteArray(Charsets.UTF_8).size > clipboardLimit) {
            clipboardResult(invoke, "size")
        } else {
            val data = ClipData.newPlainText("LocalHub", text)
            data.description.extras = PersistableBundle().apply {
                putBoolean("android.content.extra.IS_SENSITIVE", true)
            }
            clipboard.setPrimaryClip(data)
            clipboardResult(invoke, "ready")
        }
    }

    private fun keyStore() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }

    private fun key(create: Boolean): SecretKey {
        val existing = keyStore().getKey(alias, null)
        if (existing is SecretKey) return existing
        check(create)
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").run {
            init(
                KeyGenParameterSpec.Builder(
                    alias,
                    KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
                ).setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256)
                    .build()
            )
            generateKey()
        }
    }

    private inline fun storage(invoke: Invoke, action: () -> Unit) {
        try {
            action()
        } catch (_: Exception) {
            invoke.reject("Credential storage unavailable")
        }
    }

    @Command
    fun scanPairing(invoke: Invoke) {
        if (!activity.packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)) {
            scanResult(invoke, "unavailable")
            return
        }
        val options = ScanOptions()
            .setCaptureActivity(PairingScannerActivity::class.java)
            .setDesiredBarcodeFormats(ScanOptions.QR_CODE)
            .setPrompt("Scan a pairing QR from the LocalHub owner’s display")
            .setBeepEnabled(false)
            .setBarcodeImageEnabled(false)
            .setTimeout(60_000)
            .addExtra(Intents.Scan.SHOW_MISSING_CAMERA_PERMISSION_DIALOG, false)
        val intent = options.createScanIntent(activity).setFlags(0)
        startActivityForResult(invoke, intent, "pairingScanned")
    }

    @ActivityCallback
    fun pairingScanned(invoke: Invoke, result: ActivityResult) {
        val data = result.data
        when {
            data?.getBooleanExtra(Intents.Scan.MISSING_CAMERA_PERMISSION, false) == true ->
                scanResult(invoke, "denied")
            data?.getBooleanExtra(Intents.Scan.TIMEOUT, false) == true ->
                scanResult(invoke, "timed_out")
            result.resultCode != Activity.RESULT_OK ->
                scanResult(invoke, "cancelled")
            else -> {
                val value = data?.getStringExtra(Intents.Scan.RESULT)
                if (value == null || value.length > 1_200 || !value.startsWith("LHQ1:")) {
                    scanResult(invoke, "invalid")
                } else {
                    scanResult(invoke, "captured", value)
                }
            }
        }
    }

    private fun scanResult(invoke: Invoke, status: String, value: String? = null) {
        invoke.resolve(JSObject().apply {
            put("status", status)
            if (value != null) put("text", value)
        })
    }

    @Command
    fun promptCode(invoke: Invoke) {
        activity.runOnUiThread {
            if (activity.isFinishing || activity.isDestroyed) {
                invoke.resolve(JSObject())
                return@runOnUiThread
            }
            val input = EditText(activity).apply {
                isSingleLine = true
                inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
                imeOptions = EditorInfo.IME_ACTION_DONE or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
                filters = arrayOf(InputFilter.LengthFilter(69))
                hint = "Viewer pairing code"
                if (Build.VERSION.SDK_INT >= 26) importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
            }
            val margin = (24 * activity.resources.displayMetrics.density).toInt()
            val frame = FrameLayout(activity).apply {
                setPadding(margin, 0, margin, 0)
                addView(input)
            }
            val dialog = AlertDialog.Builder(activity, android.R.style.Theme_Material_Dialog_Alert)
                .setTitle("Pair with LocalHub")
                .setView(frame)
                .setNegativeButton("Cancel", null)
                .setPositiveButton("Pair", null)
                .create()
            var code: String? = null
            dialog.setOnDismissListener {
                input.text.clear()
                invoke.resolve(JSObject().apply { put("code", code) })
            }
            dialog.window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
            dialog.show()
            dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
                code = input.text.toString()
                dialog.dismiss()
            }
            input.setOnEditorActionListener { _, action, _ ->
                if (action == EditorInfo.IME_ACTION_DONE) {
                    dialog.getButton(AlertDialog.BUTTON_POSITIVE).performClick()
                    true
                } else false
            }
        }
    }

    @Command
    fun loadCredential(invoke: Invoke) = storage(invoke) {
        val encrypted = try {
            file.openRead().use { input ->
                val size = input.channel.size()
                require(size in (ivLength + 16).toLong()..(maxPayload + ivLength + 16).toLong())
                input.readBytes()
            }
        } catch (_: FileNotFoundException) {
            check(!file.baseFile.exists())
            invoke.resolve(JSObject())
            return@storage
        }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key(false), GCMParameterSpec(128, encrypted, 0, ivLength))
        val plain = cipher.doFinal(encrypted, ivLength, encrypted.size - ivLength)
        try {
            invoke.resolve(JSObject().apply { put("payload", plain.toString(Charsets.UTF_8)) })
        } finally {
            plain.fill(0)
        }
    }

    @Command
    fun saveCredential(invoke: Invoke) = storage(invoke) {
        val plain = invoke.getArgs().getString("payload").toByteArray(Charsets.UTF_8)
        try {
            require(plain.size <= maxPayload)
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.ENCRYPT_MODE, key(true))
            require(cipher.iv.size == ivLength)
            val encrypted = cipher.doFinal(plain)
            val output = file.startWrite()
            try {
                output.write(cipher.iv)
                output.write(encrypted)
                file.finishWrite(output)
            } catch (error: Exception) {
                file.failWrite(output)
                throw error
            }
            invoke.resolve()
        } finally {
            plain.fill(0)
        }
    }

    @Command
    fun clearCredential(invoke: Invoke) = storage(invoke) {
        keyStore().deleteEntry(alias)
        file.delete()
        check(!file.baseFile.exists())
        invoke.resolve()
    }
}
