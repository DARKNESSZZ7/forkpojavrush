package com.wanderstest3.pojarush.ui

import android.app.Activity
import android.net.Uri
import android.widget.Toast
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.wanderstest3.pojarush.R
import com.wanderstest3.pojarush.VpnManager
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** The VPN card: bring a WireGuard configuration, connect, and choose whether Play connects it. */
@Composable
fun VpnSettings() {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val status by VpnManager.status.collectAsStateWithLifecycle()
    var version by remember { mutableIntStateOf(0) }
    val hasConfig = remember(version) { VpnManager.hasConfig(context) }
    var pasting by remember { mutableStateOf(false) }
    var pasted by remember { mutableStateOf("") }
    var message by remember { mutableStateOf("") }

    fun toast(text: String) = Toast.makeText(context, text, Toast.LENGTH_LONG).show()

    fun save(text: String) {
        scope.launch {
            val problem = VpnManager.saveConfig(context, text)
            if (problem == null) {
                message = ""
                toast(context.getString(R.string.vpn_saved))
            } else {
                message = problem
            }
            version++
        }
    }

    fun connect() {
        scope.launch {
            val problem = VpnManager.connect(context)
            if (problem != null) message = problem else message = ""
        }
    }

    val permission = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        if (result.resultCode == Activity.RESULT_OK) connect() else message = context.getString(R.string.vpn_error_permission)
    }
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
        if (uri != null) {
            scope.launch {
                val text = withContext(Dispatchers.IO) {
                    runCatching { context.contentResolver.openInputStream(uri)?.use { it.readBytes().decodeToString() } }.getOrNull()
                }
                if (text == null) message = context.getString(R.string.vpn_error_read) else save(text)
            }
        }
    }

    PojarushCard {
        CardTitle(stringResource(R.string.vpn_title))
        Hint(stringResource(R.string.vpn_desc))
        Text(
            stringResource(
                when {
                    !hasConfig -> R.string.vpn_status_no_config
                    status == VpnManager.Status.ON -> R.string.vpn_status_on
                    status == VpnManager.Status.CONNECTING -> R.string.vpn_status_connecting
                    status == VpnManager.Status.ERROR -> R.string.vpn_status_error
                    else -> R.string.vpn_status_off
                },
            ),
        )
        if (message.isNotEmpty()) Hint(message)
        Row(modifier = Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (hasConfig) {
                if (status == VpnManager.Status.ON) {
                    OutlinedButton(onClick = { scope.launch { VpnManager.disconnect(context) } }) {
                        Text(stringResource(R.string.vpn_disconnect))
                    }
                } else {
                    Button(
                        enabled = status != VpnManager.Status.CONNECTING,
                        onClick = {
                            val ask = VpnManager.permissionIntent(context)
                            if (ask != null) permission.launch(ask) else connect()
                        },
                    ) { Text(stringResource(R.string.vpn_connect)) }
                }
            }
            OutlinedButton(onClick = { picker.launch(arrayOf("*/*")) }) { Text(stringResource(R.string.vpn_import_file)) }
            OutlinedButton(onClick = { pasting = true }) { Text(stringResource(R.string.vpn_paste)) }
            if (hasConfig) {
                OutlinedButton(onClick = {
                    scope.launch {
                        VpnManager.removeConfig(context)
                        version++
                    }
                }) { Text(stringResource(R.string.vpn_remove)) }
            }
        }
        if (hasConfig) {
            SettingSwitch(
                stringResource(R.string.vpn_auto), VpnManager.autoConnect(context), stringResource(R.string.vpn_auto_desc),
            ) { VpnManager.setAutoConnect(context, it) }
            SettingSwitch(
                stringResource(R.string.vpn_only_app), VpnManager.onlyThisApp(context), stringResource(R.string.vpn_only_app_desc),
            ) {
                VpnManager.setOnlyThisApp(context, it)
                // The rule is read when the tunnel comes up.
                if (status == VpnManager.Status.ON) message = context.getString(R.string.vpn_reconnect)
            }
        }
    }

    if (pasting) {
        AlertDialog(
            onDismissRequest = { pasting = false },
            title = { Text(stringResource(R.string.vpn_paste)) },
            text = {
                OutlinedTextField(
                    value = pasted,
                    onValueChange = { pasted = it },
                    modifier = Modifier.fillMaxWidth(),
                    minLines = 6,
                    maxLines = 12,
                    placeholder = { Text("[Interface]\nPrivateKey = …\nAddress = …\n\n[Peer]\nPublicKey = …\nEndpoint = …\nAllowedIPs = 0.0.0.0/0") },
                )
            },
            confirmButton = {
                TextButton(onClick = {
                    pasting = false
                    save(pasted)
                    pasted = ""
                }) { Text(stringResource(R.string.vpn_save)) }
            },
            dismissButton = { TextButton(onClick = { pasting = false }) { Text(stringResource(android.R.string.cancel)) } },
        )
    }
}
