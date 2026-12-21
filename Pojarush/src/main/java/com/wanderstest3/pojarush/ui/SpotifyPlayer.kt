package com.wanderstest3.pojarush.ui

import android.annotation.SuppressLint
import android.app.Activity
import android.app.Application
import android.content.Context
import android.content.MutableContextWrapper
import android.os.Bundle
import android.widget.FrameLayout
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.PermissionRequest
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import com.wanderstest3.pojarush.KeepAliveService
import com.wanderstest3.pojarush.R
import com.wanderstest3.pojarush.SpotifyKeepAliveService

/**
 * Spotify inside the launcher: opens the Spotify web player (open.spotify.com) in a WebView.
 * The person logs in once with their own account; cookies persist, so the next time it opens
 * already signed in. The WebView is kept alive (only detached) when the screen is closed so the
 * music keeps playing while the launcher is used.
 */
object SpotifyPlayer {
    private const val HOME = "https://open.spotify.com/"
    // The web player refuses mobile browsers; present as desktop Chrome.
    private const val DESKTOP_UA =
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36"

    private var web: WebView? = null
    private var callbacks: Application.ActivityLifecycleCallbacks? = null

    @SuppressLint("SetJavaScriptEnabled")
    fun webView(context: Context): WebView {
        web?.let { return it }
        val app = context.applicationContext as Application
        // Built on an application-level context so the page does not hold the Activity; the real
        // Activity is swapped in while the screen is open (see attach).
        val view = WebView(MutableContextWrapper(app))
        view.apply {
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.databaseEnabled = true
            settings.mediaPlaybackRequiresUserGesture = false
            settings.userAgentString = DESKTOP_UA
            settings.useWideViewPort = true
            settings.loadWithOverviewMode = true
            settings.setSupportZoom(true)
            settings.builtInZoomControls = true
            settings.displayZoomControls = false
            settings.mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            val cookies = CookieManager.getInstance()
            cookies.setAcceptCookie(true)
            cookies.setAcceptThirdPartyCookies(this, true)
            webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest) = false
                override fun onPageFinished(view: WebView, url: String?) {
                    CookieManager.getInstance().flush()
                }
            }
            webChromeClient = object : WebChromeClient() {
                // Spotify asks for protected-media (Widevine) access to play music.
                override fun onPermissionRequest(request: PermissionRequest) {
                    val allowed = request.resources.filter { it == PermissionRequest.RESOURCE_PROTECTED_MEDIA_ID }
                    if (allowed.isNotEmpty()) request.grant(allowed.toTypedArray()) else request.deny()
                }
            }
            loadUrl(HOME)
        }
        web = view
        watchLifecycle(app)
        KeepAliveService.start(app, SpotifyKeepAliveService::class.java)
        return view
    }

    /// The WebView only plays while the page thinks it is visible: when the launcher goes to the
    /// background Chromium would pause the timers and the audio. Resuming it on every stop keeps
    /// the music going, and the foreground service keeps the process from being killed.
    private fun watchLifecycle(app: Application) {
        if (callbacks != null) return
        val cb = object : Application.ActivityLifecycleCallbacks {
            override fun onActivityStopped(activity: Activity) {
                web?.let { it.onResume(); it.resumeTimers() }
            }
            override fun onActivityPaused(activity: Activity) {
                web?.let { it.onResume(); it.resumeTimers() }
            }
            override fun onActivityDestroyed(activity: Activity) {
                // The page must not be torn down with the screen that held it.
                val view = web ?: return
                if ((view.context as? MutableContextWrapper)?.baseContext === activity) {
                    (view.parent as? ViewGroup)?.removeView(view)
                    (view.context as MutableContextWrapper).baseContext = activity.applicationContext
                }
            }
            override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) {}
            override fun onActivityStarted(activity: Activity) {}
            override fun onActivityResumed(activity: Activity) {}
            override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) {}
        }
        app.registerActivityLifecycleCallbacks(cb)
        callbacks = cb
    }

    /// Puts the page where it can be used: inside the screen the person is looking at.
    fun attach(activity: Activity, container: ViewGroup) {
        val view = web ?: return
        (view.parent as? ViewGroup)?.removeView(view)
        (view.context as? MutableContextWrapper)?.baseContext = activity
        container.addView(view, ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        view.onResume()
    }

    /// Screen closed: the page keeps living, parked in a 1 px corner of the window (still attached,
    /// so Chromium treats it as shown and the music does not stop).
    fun park(activity: Activity) {
        val view = web ?: return
        (view.parent as? ViewGroup)?.removeView(view)
        val content = activity.findViewById<ViewGroup>(android.R.id.content) ?: return
        content.addView(view, FrameLayout.LayoutParams(1, 1).apply { gravity = android.view.Gravity.BOTTOM or android.view.Gravity.END })
        view.alpha = 0.01f
        view.onResume()
        view.resumeTimers()
        CookieManager.getInstance().flush()
    }

    fun isRunning() = web != null

    fun playPause() = click("control-button-playpause")
    fun next() = click("control-button-skip-forward")
    fun previous() = click("control-button-skip-back")

    private fun click(testId: String) {
        web?.evaluateJavascript(
            "(function(){var b=document.querySelector('[data-testid=\"$testId\"]');if(b){b.click();}})();",
            null,
        )
    }

    fun stop(context: Context) {
        web?.apply {
            loadUrl("about:blank")
            (parent as? ViewGroup)?.removeView(this)
            destroy()
        }
        web = null
        callbacks?.let { (context.applicationContext as Application).unregisterActivityLifecycleCallbacks(it) }
        callbacks = null
        KeepAliveService.stop(context.applicationContext, SpotifyKeepAliveService::class.java)
    }
}

private tailrec fun Context.findActivity(): Activity? = when (this) {
    is Activity -> this
    is android.content.ContextWrapper -> baseContext.findActivity()
    else -> null
}

@Composable
fun SpotifyCard() {
    val context = LocalContext.current
    val activity = remember(context) { context.findActivity() }
    var open by remember { mutableStateOf(false) }
    PojarushCard {
        Text(stringResource(R.string.spotify_title), style = MaterialTheme.typography.titleMedium)
        Text(
            stringResource(R.string.spotify_desc),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Button(onClick = { open = true }) { Text(stringResource(R.string.spotify_open)) }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp), modifier = Modifier.fillMaxWidth()) {
            OutlinedButton(onClick = { SpotifyPlayer.previous() }) { Text("\u23EE") }
            OutlinedButton(onClick = { SpotifyPlayer.playPause() }) { Text("\u23EF") }
            OutlinedButton(onClick = { SpotifyPlayer.next() }) { Text("\u23ED") }
            OutlinedButton(onClick = { SpotifyPlayer.stop(context) }) { Text(stringResource(R.string.spotify_stop)) }
        }
    }
    if (open) {
        val close: () -> Unit = {
            open = false
            if (activity != null) SpotifyPlayer.park(activity)
        }
        Dialog(
            onDismissRequest = close,
            properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false),
        ) {
            Column(modifier = Modifier.fillMaxSize(), horizontalAlignment = Alignment.CenterHorizontally) {
                AndroidView(
                    modifier = Modifier.weight(1f).fillMaxWidth(),
                    factory = { ctx ->
                        SpotifyPlayer.webView(ctx)
                        FrameLayout(ctx).also { holder ->
                            activity?.let { SpotifyPlayer.attach(it, holder) }
                        }
                    },
                )
                Button(
                    modifier = Modifier.fillMaxWidth().padding(8.dp),
                    onClick = close,
                ) { Text(stringResource(R.string.spotify_close)) }
            }
        }
    }
}
