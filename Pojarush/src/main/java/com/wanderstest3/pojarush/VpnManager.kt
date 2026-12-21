package com.wanderstest3.pojarush

import android.content.Context
import android.net.VpnService
import com.wireguard.android.backend.GoBackend
import com.wireguard.android.backend.Tunnel
import com.wireguard.config.Config
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.withContext
import java.io.ByteArrayInputStream
import java.io.File

/**
 * The launcher's VPN: a WireGuard tunnel the player brings (a `.conf` from their own server, Cloudflare WARP, Mullvad,
 * Proton...). By default only this app goes through it, so the rest of the phone keeps its own connection. The tunnel
 * lives in the launcher's process; the game's process shares the app's uid, so its sockets are routed through it too.
 */
object VpnManager {
    enum class Status { OFF, CONNECTING, ON, ERROR }

    private const val PREFS = "vpn"
    private const val KEY_AUTO = "auto"
    private const val KEY_ONLY_APP = "only_app"
    private const val TUNNEL_NAME = "pojarush"

    private val _status = MutableStateFlow(Status.OFF)
    val status: StateFlow<Status> = _status.asStateFlow()

    /** The last failure, in the library's words; empty when there is none. */
    private val _error = MutableStateFlow("")
    val error: StateFlow<String> = _error.asStateFlow()

    private val tunnel = object : Tunnel {
        override fun getName(): String = TUNNEL_NAME
        override fun onStateChange(newState: Tunnel.State) {
            _status.value = if (newState == Tunnel.State.UP) Status.ON else Status.OFF
        }
    }

    @Volatile
    private var backend: GoBackend? = null

    private fun backend(context: Context): GoBackend =
        backend ?: synchronized(this) {
            backend ?: GoBackend(context.applicationContext).also { backend = it }
        }

    private fun prefs(context: Context) = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    private fun configFile(context: Context) = File(context.filesDir, "vpn/wireguard.conf")

    fun hasConfig(context: Context): Boolean = configFile(context).isFile

    /** The saved configuration's text, or null. */
    fun configText(context: Context): String? = runCatching { configFile(context).takeIf { it.isFile }?.readText() }.getOrNull()

    /** Connect on Play, when the phone already allowed the VPN to this app. */
    fun autoConnect(context: Context): Boolean = prefs(context).getBoolean(KEY_AUTO, false)

    fun setAutoConnect(context: Context, value: Boolean) = prefs(context).edit().putBoolean(KEY_AUTO, value).apply()

    /** Only this app goes through the tunnel (default), instead of the whole phone. */
    fun onlyThisApp(context: Context): Boolean = prefs(context).getBoolean(KEY_ONLY_APP, true)

    fun setOnlyThisApp(context: Context, value: Boolean) = prefs(context).edit().putBoolean(KEY_ONLY_APP, value).apply()

    /** The system's VPN permission dialog, or null when it was already granted. */
    fun permissionIntent(context: Context) = VpnService.prepare(context)

    /** Checks the text is a WireGuard configuration and saves it. Returns the reason when it is not. */
    suspend fun saveConfig(context: Context, text: String): String? = withContext(Dispatchers.IO) {
        val clean = text.trim().replace("\r\n", "\n")
        if (clean.isEmpty()) return@withContext context.getString(R.string.vpn_error_empty)
        runCatching { Config.parse(ByteArrayInputStream(clean.toByteArray())) }
            .onFailure { return@withContext it.message ?: context.getString(R.string.vpn_error_invalid) }
        runCatching {
            val file = configFile(context)
            file.parentFile?.mkdirs()
            file.writeText(clean + "\n")
        }.exceptionOrNull()?.let { return@withContext it.message ?: context.getString(R.string.vpn_error_invalid) }
        null
    }

    /** Removes the configuration, after bringing the tunnel down. */
    suspend fun removeConfig(context: Context) {
        disconnect(context)
        withContext(Dispatchers.IO) { configFile(context).delete() }
    }

    /**
     * The configuration as it goes to the tunnel: with the app rule (`IncludedApplications`) in `[Interface]`, replacing
     * any the file had, so a config that came with its own list of apps still follows the switch.
     */
    internal fun withAppRule(text: String, packageName: String?): String {
        val kept = text.lines().filterNot {
            val key = it.substringBefore('=').trim()
            key.equals("IncludedApplications", true) || key.equals("ExcludedApplications", true)
        }
        if (packageName == null) return kept.joinToString("\n")
        val at = kept.indexOfFirst { it.trim().equals("[Interface]", true) }
        if (at < 0) return kept.joinToString("\n")
        return (kept.take(at + 1) + "IncludedApplications = $packageName" + kept.drop(at + 1)).joinToString("\n")
    }

    /**
     * Brings the tunnel up. The VPN permission must have been granted ([permissionIntent] returned null, or the player
     * answered its dialog). Returns the reason when it did not come up.
     */
    suspend fun connect(context: Context): String? = withContext(Dispatchers.IO) {
        val text = configText(context) ?: return@withContext context.getString(R.string.vpn_error_no_config)
        if (permissionIntent(context) != null) return@withContext context.getString(R.string.vpn_error_permission)
        _status.value = Status.CONNECTING
        _error.value = ""
        runCatching {
            val rule = if (onlyThisApp(context)) context.packageName else null
            val config = Config.parse(ByteArrayInputStream(withAppRule(text, rule).toByteArray()))
            backend(context).setState(tunnel, Tunnel.State.UP, config)
        }.fold(
            onSuccess = {
                _status.value = Status.ON
                null
            },
            onFailure = {
                _status.value = Status.ERROR
                val reason = it.message ?: it.javaClass.simpleName
                _error.value = reason
                reason
            },
        )
    }

    suspend fun disconnect(context: Context) = withContext(Dispatchers.IO) {
        val current = backend ?: return@withContext
        runCatching { current.setState(tunnel, Tunnel.State.DOWN, null) }
        _status.value = Status.OFF
    }

    /** Before Play: brings the tunnel up if the player asked for that and the phone allows it, without any dialog. */
    suspend fun connectForPlay(context: Context) {
        if (!autoConnect(context) || !hasConfig(context) || status.value == Status.ON) return
        if (permissionIntent(context) != null) return
        connect(context)
    }
}
