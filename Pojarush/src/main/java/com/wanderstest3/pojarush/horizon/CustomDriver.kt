package com.wanderstest3.pojarush.horizon

import android.content.Context
import android.net.Uri
import android.os.Build
import org.json.JSONObject
import java.io.File
import java.util.zip.ZipInputStream

/// A custom Vulkan driver for Qualcomm Adreno phones (Turnip, for one), loaded through
/// libadrenotools. Only Adreno takes one: on Mali, PowerVR and the rest the option is hidden and
/// the game never gets the driver. Experimental, and off until the player turns it on.
object CustomDriver {
    /// Separates the pieces of what a launch carries (directory and library name).
    private const val SEP = "\u001f"

    /// One folder per imported driver: vk-drivers/<id>/ holds its files, "library" and "label".
    private fun root(context: Context) = File(context.filesDir, "vk-drivers")
    private fun dir(context: Context, id: String) = File(root(context), id)
    private fun activeId(context: Context) = com.wanderstest3.pojarush.controls.ControlSettings(context).customDriverId

    /// A driver in the library.
    data class Entry(val id: String, val label: String)

    /// The earlier single-driver layout (vk-driver/) becomes the first entry of the library.
    private fun migrate(context: Context) {
        val old = File(context.filesDir, "vk-driver")
        if (!old.isDirectory) return
        root(context).mkdirs()
        val target = dir(context, "d0")
        if (!target.exists() && old.renameTo(target)) {
            val settings = com.wanderstest3.pojarush.controls.ControlSettings(context)
            if (settings.customDriverId.isEmpty()) settings.customDriverId = "d0"
        } else {
            old.deleteRecursively()
        }
    }

    /// Every valid driver in the library, oldest first.
    fun list(context: Context): List<Entry> {
        migrate(context)
        return root(context).listFiles { f -> f.isDirectory }.orEmpty()
            .sortedBy { it.name.removePrefix("d").toLongOrNull() ?: 0L }
            .mapNotNull { d ->
                val label = runCatching { File(d, "label").readText().trim() }.getOrNull()?.takeIf { it.isNotEmpty() }
                val lib = runCatching { File(d, "library").readText().trim() }.getOrNull()
                if (label != null && !lib.isNullOrEmpty() && File(d, lib).isFile) Entry(d.name, label) else null
            }
    }

    /// Chooses which driver a launch uses.
    fun select(context: Context, id: String) {
        com.wanderstest3.pojarush.controls.ControlSettings(context).customDriverId = id
        clearDisabled(context)
    }

    /// The selected driver, or null when none is (or the selected one is gone).
    fun active(context: Context): Entry? = list(context).firstOrNull { it.id == activeId(context) }
    private fun disabledFlag(context: Context) = File(context.filesDir, "vk-driver-disabled")

    /// Qualcomm phones are the Adreno ones; "qcom" is what their board reports as hardware.
    fun isAdreno(): Boolean = Build.HARDWARE.equals("qcom", ignoreCase = true)

    /// The option shows only on an Adreno phone, on 64-bit, with this build's support libraries in place.
    fun supported(context: Context): Boolean =
        isAdreno() && Build.SUPPORTED_64_BIT_ABIS.isNotEmpty() &&
            File(context.applicationInfo.nativeLibraryDir, "libpojadreno.so").exists()

    /// The imported driver's name for display, or null when none is imported.
    fun label(context: Context): String? = active(context)?.label

    private fun libraryName(context: Context, id: String): String? =
        runCatching { File(dir(context, id), "library").readText().trim() }.getOrNull()
            ?.takeIf { it.isNotEmpty() && File(dir(context, id), it).isFile }

    /// True when a launch crashed with the driver and it was switched off (the player can turn it on again).
    fun wasDisabled(context: Context): Boolean = disabledFlag(context).exists()

    fun clearDisabled(context: Context) {
        disabledFlag(context).delete()
    }

    fun disableAfterCrash(context: Context) {
        runCatching { disabledFlag(context).writeText("1") }
    }

    /// Imports a driver package: a zip with the driver library and, usually, a meta.json naming it
    /// (the layout Turnip builds are shared in), or the driver's .so alone.
    /// Adds it to the library, selects it, and returns the new entry.
    fun import(context: Context, uri: Uri): Entry {
        val staging = File(context.filesDir, "vk-driver-new")
        staging.deleteRecursively()
        staging.mkdirs()
        try {
            val input = context.contentResolver.openInputStream(uri) ?: error("cannot open the file")
            input.buffered().use { raw ->
                raw.mark(4)
                val head = ByteArray(2)
                val n = raw.read(head)
                raw.reset()
                if (n == 2 && head[0] == 'P'.code.toByte() && head[1] == 'K'.code.toByte()) {
                    ZipInputStream(raw).use { zip ->
                        var total = 0L
                        generateSequence { zip.nextEntry }.forEach { entry ->
                            // Only the file's own name: nothing leaves the staging folder.
                            val name = entry.name.substringAfterLast('/')
                            if (!entry.isDirectory && name.isNotEmpty() && (name == "meta.json" || name.endsWith(".so"))) {
                                File(staging, name).outputStream().use { out ->
                                    total += zip.copyTo(out)
                                    if (total > 400L * 1024 * 1024) error("the file is too big")
                                }
                            }
                        }
                    }
                } else {
                    File(staging, "driver.so").outputStream().use { raw.copyTo(it) }
                }
            }
            val meta = File(staging, "meta.json").takeIf { it.isFile }
                ?.let { runCatching { JSONObject(it.readText()) }.getOrNull() }
            val library = meta?.optString("libraryName")?.takeIf { it.isNotEmpty() && File(staging, it).isFile }
                ?: staging.listFiles { f -> f.name.endsWith(".so") }?.firstOrNull()?.name
                ?: error("no driver library (.so) in the file")
            val label = meta?.optString("name")?.takeIf { it.isNotEmpty() } ?: library
            File(staging, "library").writeText(library)
            File(staging, "label").writeText(label)
            migrate(context)
            root(context).mkdirs()
            val id = "d" + System.currentTimeMillis()
            if (!staging.renameTo(dir(context, id))) error("cannot store the driver")
            select(context, id)
            return Entry(id, label)
        } finally {
            staging.deleteRecursively()
        }
    }

    fun remove(context: Context, id: String) {
        dir(context, id).deleteRecursively()
        val settings = com.wanderstest3.pojarush.controls.ControlSettings(context)
        if (settings.customDriverId == id) {
            settings.customDriverId = ""
            settings.customDriver = false
        }
    }

    /// What a launch carries for the game: the driver's directory and library name, or "" when the
    /// game should use the system's driver (off, no driver, switched off after a crash, not Adreno).
    fun launchValue(context: Context, enabled: Boolean): String {
        if (!enabled || !supported(context) || wasDisabled(context)) return ""
        val id = active(context)?.id ?: return ""
        val library = libraryName(context, id) ?: return ""
        return dir(context, id).absolutePath + SEP + library
    }

    /// Hands a launch's driver to the native game as environment variables (HorizonActivity calls
    /// this before the game starts).
    fun applyEnvironment(context: Context, value: String, setenv: (String, String?) -> Unit) {
        val parts = value.split(SEP)
        if (parts.size != 2 || parts.any { it.isEmpty() }) {
            setenv("HORIZON_VK_DRIVER_DIR", null)
            setenv("HORIZON_VK_DRIVER_NAME", null)
            return
        }
        val tmp = File(context.cacheDir, "vk-driver-tmp").apply { mkdirs() }
        setenv("HORIZON_VK_DRIVER_DIR", parts[0])
        setenv("HORIZON_VK_DRIVER_NAME", parts[1])
        setenv("HORIZON_VK_HOOK_DIR", context.applicationInfo.nativeLibraryDir)
        setenv("HORIZON_VK_TMP_DIR", tmp.absolutePath)
    }
}
