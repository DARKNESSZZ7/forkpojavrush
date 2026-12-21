package com.wanderstest3.pojarush.ui

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import com.wanderstest3.pojarush.R
import com.wanderstest3.pojarush.horizon.GamePerformance as Perf

private val UPLOAD_STEPS = listOf(0, 256, 512, 1024, 2048, 4096, 8192, 16384)

/** Performance presets and fine settings, written to the game's option files; they apply at the next start. */
@Composable
fun PerformanceSettings() {
    val context = LocalContext.current
    var version by remember { mutableIntStateOf(0) }
    val ready = remember(version) { Perf.optionsReady() }
    val active = remember(version) { Perf.activePreset() }
    val cores = remember { Runtime.getRuntime().availableProcessors().coerceAtLeast(1) }
    fun changed(key: String, value: Any) {
        Perf.set(key, value)
        Perf.customize()
        version++
    }

    val controls = remember { com.wanderstest3.pojarush.controls.ControlSettings(context) }
    var stabilize by remember { androidx.compose.runtime.mutableStateOf(controls.stabilizeFps) }
    PojarushCard {
        CardTitle(stringResource(R.string.fps_stabilizer_title))
        SettingSwitch(stringResource(R.string.fps_stabilizer), stabilize, stringResource(R.string.fps_stabilizer_desc)) {
            stabilize = it
            controls.stabilizeFps = it
            // The cap is what keeps the phone cool enough to hold 60.
            if (it && ready && Perf.int(Perf.MAX_FPS, 120) > 60) changed(Perf.MAX_FPS, 60)
        }
        Hint(stringResource(R.string.fps_stabilizer_hint))
    }

    PojarushCard {
        CardTitle(stringResource(R.string.perf_title))
        Hint(stringResource(R.string.perf_desc))
        Row(modifier = Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            listOf(
                Perf.Preset.BATTERY to R.string.perf_preset_battery,
                Perf.Preset.PERFORMANCE to R.string.perf_preset_performance,
                Perf.Preset.BALANCED to R.string.perf_preset_balanced,
                Perf.Preset.QUALITY to R.string.perf_preset_quality,
            ).forEach { (preset, label) ->
                FilterChip(selected = active == preset, onClick = {
                    Perf.applyPreset(preset)
                    version++
                }, label = { Text(stringResource(label)) })
            }
        }
        if (!ready) Hint(stringResource(R.string.perf_need_start))
    }

    if (ready) {
        PojarushCard {
            CardTitle(stringResource(R.string.perf_distance_title))
            val renderDistance = Perf.int(Perf.RENDER_DISTANCE, 12).coerceIn(2, 32)
            SettingSlider(
                stringResource(R.string.perf_render_distance), renderDistance.toFloat(), 2f..32f, 1f,
                { context.getString(R.string.perf_chunks_value, it.toInt()) }, default = 12f,
            ) { changed(Perf.RENDER_DISTANCE, it.toInt()) }
            val simulationDistance = Perf.int(Perf.SIMULATION_DISTANCE, 12).coerceIn(5, 32)
            SettingSlider(
                stringResource(R.string.perf_simulation_distance), simulationDistance.toFloat(), 5f..32f, 1f,
                { context.getString(R.string.perf_chunks_value, it.toInt()) }, default = 12f,
            ) { changed(Perf.SIMULATION_DISTANCE, it.toInt()) }
            val maxFps = Perf.int(Perf.MAX_FPS, 120).coerceIn(30, 260)
            SettingSlider(
                stringResource(R.string.perf_max_fps), maxFps.toFloat(), 30f..260f, 10f,
                { if (it >= 260f) context.getString(R.string.perf_unlimited) else it.toInt().toString() }, default = 120f,
            ) { changed(Perf.MAX_FPS, (Math.round(it / 10f) * 10).coerceIn(30, 260)) }
        }

        PojarushCard {
            CardTitle(stringResource(R.string.perf_effects_title))
            ChoiceRow(
                stringResource(R.string.perf_particles),
                listOf(0 to R.string.perf_particles_all, 1 to R.string.perf_particles_decreased, 2 to R.string.perf_particles_minimal),
                Perf.int(Perf.PARTICLES, 0),
            ) { changed(Perf.PARTICLES, it) }
            ChoiceRow(
                stringResource(R.string.perf_clouds),
                listOf("false" to R.string.perf_clouds_off, "fast" to R.string.perf_clouds_fast, "true" to R.string.perf_clouds_fancy),
                Perf.clouds(),
            ) {
                Perf.setClouds(it)
                Perf.customize()
                version++
            }
            val entityDistance = Perf.double(Perf.ENTITY_DISTANCE, 1.0).coerceIn(0.5, 2.0)
            SettingSlider(
                stringResource(R.string.perf_entity_distance), entityDistance.toFloat(), 0.5f..2.0f, 0.25f,
                { "${fmt(it)}x" }, default = 1.0f,
            ) { changed(Perf.ENTITY_DISTANCE, (Math.round(it * 4f) / 4.0).coerceIn(0.5, 2.0)) }
            val biomeBlend = Perf.int(Perf.BIOME_BLEND, 2).coerceIn(0, 7)
            SettingSlider(
                stringResource(R.string.perf_biome_blend), biomeBlend.toFloat(), 0f..7f, 1f,
                { it.toInt().toString() }, default = 2f,
            ) { changed(Perf.BIOME_BLEND, it.toInt()) }
            SettingSwitch(stringResource(R.string.perf_shadows), Perf.bool(Perf.ENTITY_SHADOWS, true)) { changed(Perf.ENTITY_SHADOWS, it) }
            SettingSwitch(stringResource(R.string.perf_leaves), Perf.bool(Perf.CUTOUT_LEAVES, true)) { changed(Perf.CUTOUT_LEAVES, it) }
        }
    }

    PojarushCard {
        CardTitle(stringResource(R.string.perf_engine_title))
        SettingSwitch(
            stringResource(R.string.perf_animated_textures), Perf.bool(Perf.ANIMATED_TEXTURES, true),
        ) { changed(Perf.ANIMATED_TEXTURES, it) }
        SettingSwitch(stringResource(R.string.perf_weather), Perf.bool(Perf.WEATHER, true)) { changed(Perf.WEATHER, it) }
        SettingSwitch(
            stringResource(R.string.perf_cave_culling), Perf.bool(Perf.CAVE_CULLING, true),
            stringResource(R.string.perf_cave_culling_desc),
        ) { changed(Perf.CAVE_CULLING, it) }
        SettingSwitch(
            stringResource(R.string.perf_entity_culling), Perf.bool(Perf.ENTITY_CULLING, false),
            stringResource(R.string.perf_entity_culling_desc),
        ) { changed(Perf.ENTITY_CULLING, it) }
        val workers = Perf.int(Perf.WORKERS, 0).coerceIn(0, cores)
        SettingSlider(
            stringResource(R.string.perf_workers), workers.toFloat(), 0f..cores.toFloat(), 1f,
            { if (it < 1f) context.getString(R.string.perf_workers_auto) else it.toInt().toString() }, default = 0f,
        ) { changed(Perf.WORKERS, it.toInt()) }
        val chunkUpdates = Perf.int(Perf.CHUNK_UPDATES, 0).coerceIn(0, 64)
        SettingSlider(
            stringResource(R.string.perf_chunk_updates), chunkUpdates.toFloat(), 0f..64f, 1f,
            { if (it < 1f) context.getString(R.string.perf_unlimited) else it.toInt().toString() }, default = 0f,
        ) { changed(Perf.CHUNK_UPDATES, it.toInt()) }
        Hint(stringResource(R.string.perf_chunk_updates_desc))
        val budget = Perf.int(Perf.UPLOAD_BUDGET, 0)
        val budgetIndex = UPLOAD_STEPS.indexOfFirst { it >= budget }.let { if (it < 0) UPLOAD_STEPS.lastIndex else it }
        SettingSlider(
            stringResource(R.string.perf_upload_budget), budgetIndex.toFloat(), 0f..UPLOAD_STEPS.lastIndex.toFloat(), 1f,
            {
                val kib = UPLOAD_STEPS[it.toInt().coerceIn(0, UPLOAD_STEPS.lastIndex)]
                when {
                    kib == 0 -> context.getString(R.string.perf_unlimited)
                    kib >= 1024 -> context.getString(R.string.perf_upload_mib, kib / 1024)
                    else -> context.getString(R.string.perf_upload_kib, kib)
                }
            },
            default = 0f,
        ) { changed(Perf.UPLOAD_BUDGET, UPLOAD_STEPS[it.toInt().coerceIn(0, UPLOAD_STEPS.lastIndex)]) }
        OutlinedButton(onClick = {
            Perf.reset()
            version++
        }) { Text(stringResource(R.string.perf_reset)) }
    }
}

@Composable
private fun <T> ChoiceRow(label: String, options: List<Pair<T, Int>>, selected: T, onSelect: (T) -> Unit) {
    Text(label, style = MaterialTheme.typography.bodyMedium)
    Row(modifier = Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        options.forEach { (value, text) ->
            FilterChip(selected = selected == value, onClick = { onSelect(value) }, label = { Text(stringResource(text)) })
        }
    }
}
