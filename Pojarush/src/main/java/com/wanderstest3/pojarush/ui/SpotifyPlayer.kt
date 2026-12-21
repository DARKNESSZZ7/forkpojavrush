package com.wanderstest3.pojarush.ui

import android.annotation.SuppressLint
import android.content.Context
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
import com.wanderstest3.pojarush.R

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

    @SuppressLint("SetJavaScriptEnabled")
    fun webView(context: Context): WebView {
        web?.let { return it }
        val view = WebView(context)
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
        return view
    }

    fun detach() {
        val view = web ?: return
        (view.parent as? ViewGroup)?.removeView(view)
        CookieManager.getInstance().flush()
    }

    fun playPause() = click("control-button-playpause")
    fun next() = click("control-button-skip-forward")
    fun previous() = click("control-button-skip-back")

    private fun click(testId: String) {
        web?.evaluateJavascript(
            "(function(){var b=document.querySelector('[data-testid=\"$testId\"]');if(b){b.click();}})();",
            null,
        )
    }

    fun stop() {
        web?.apply {
            loadUrl("about:blank")
            (parent as? ViewGroup)?.removeView(this)
            destroy()
        }
        web = null
    }
}

@Composable
fun SpotifyCard() {
    val context = LocalContext.current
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
            OutlinedButton(onClick = { SpotifyPlayer.previous() }) { Text("⏮") }
            OutlinedButton(onClick = { SpotifyPlayer.playPause() }) { Text("⏯") }
            OutlinedButton(onClick = { SpotifyPlayer.next() }) { Text("⏭") }
            OutlinedButton(onClick = { SpotifyPlayer.stop() }) { Text(stringResource(R.string.spotify_stop)) }
        }
    }
    if (open) {
        Dialog(
            onDismissRequest = { open = false; SpotifyPlayer.detach() },
            properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false),
        ) {
            Column(modifier = Modifier.fillMaxSize(), horizontalAlignment = Alignment.CenterHorizontally) {
                AndroidView(
                    modifier = Modifier.weight(1f).fillMaxWidth(),
                    factory = { ctx ->
                        SpotifyPlayer.detach()
                        SpotifyPlayer.webView(ctx)
                    },
                )
                Button(
                    modifier = Modifier.fillMaxWidth().padding(8.dp),
                    onClick = { open = false; SpotifyPlayer.detach() },
                ) { Text(stringResource(R.string.spotify_close)) }
            }
        }
    }
}
