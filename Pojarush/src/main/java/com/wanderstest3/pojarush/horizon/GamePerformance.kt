package com.wanderstest3.pojarush.horizon

import java.io.File

/**
 * The performance settings the launcher edits in the game's own files: `options.txt` (vanilla's keys) and
 * `horizon-graphics.txt` (Horizon's). The game reads both when it starts, so a change applies at the next start.
 */
object GamePerformance {
    enum class Preset { BATTERY, PERFORMANCE, BALANCED, QUALITY }

    // options.txt
    const val RENDER_DISTANCE = "renderDistance"
    const val SIMULATION_DISTANCE = "simulationDistance"
    const val MAX_FPS = "maxFps"
    const val PARTICLES = "particles"
    const val CLOUDS = "renderClouds"
    const val ENTITY_DISTANCE = "entityDistanceScaling"
    const val ENTITY_SHADOWS = "entityShadows"
    const val BIOME_BLEND = "biomeBlendRadius"
    const val MIPMAPS = "mipmapLevels"
    const val WEATHER_RADIUS = "weatherRadius"
    const val CUTOUT_LEAVES = "cutoutLeaves"
    private const val GRAPHICS_PRESET = "graphicsPreset"

    // horizon-graphics.txt
    const val CAVE_CULLING = "caveCulling"
    const val ENTITY_CULLING = "entityCulling"
    const val ANIMATED_TEXTURES = "animatedTextures"
    const val WEATHER = "weather"
    const val CHUNK_UPDATES = "chunkUpdates"
    const val UPLOAD_BUDGET = "uploadBudgetKiB"
    const val WORKERS = "workers"
    const val FXAA = "fxaa"
    const val TAA = "taa"
    const val LOD_DISTANCE = "lodDistance"
    private const val HORIZON_PRESET = "preset"

    private val optionKeys = listOf(
        RENDER_DISTANCE, SIMULATION_DISTANCE, MAX_FPS, PARTICLES, CLOUDS, ENTITY_DISTANCE, ENTITY_SHADOWS,
        BIOME_BLEND, MIPMAPS, WEATHER_RADIUS, CUTOUT_LEAVES, GRAPHICS_PRESET,
    )
    private val graphicsKeys = listOf(
        CAVE_CULLING, ENTITY_CULLING, ANIMATED_TEXTURES, WEATHER, CHUNK_UPDATES, UPLOAD_BUDGET, WORKERS,
        FXAA, TAA, LOD_DISTANCE, HORIZON_PRESET,
    )

    private val optionsFile get() = File(HorizonManager.gameDir, "options.txt")
    private val graphicsFile get() = File(HorizonManager.gameDir, "horizon-graphics.txt")
    private fun fileFor(key: String) = if (key in optionKeys) optionsFile else graphicsFile

    /**
     * Vanilla's options exist once the game has started once. They are never created from here: a file without its
     * `version:` line is read as an old one and run through the game's upgrade steps.
     */
    fun optionsReady(): Boolean = runCatching {
        optionsFile.takeIf { it.isFile }?.useLines { lines -> lines.any { it.startsWith("version:") } } ?: false
    }.getOrDefault(false)

    private fun quote(v: String) = "\"$v\""

    private fun render(v: Any): String = v.toString()

    private fun read(key: String): String? = runCatching {
        fileFor(key).takeIf { it.isFile }?.useLines { lines ->
            lines.firstOrNull { it.startsWith("$key:") }?.substringAfter(':')?.trim()
        }
    }.getOrNull()

    fun int(key: String, default: Int): Int = read(key)?.toIntOrNull() ?: default
    fun double(key: String, default: Double): Double = read(key)?.toDoubleOrNull() ?: default
    fun bool(key: String, default: Boolean): Boolean = when (read(key)) {
        "true" -> true
        "false" -> false
        else -> default
    }

    /** `false`, `fast` or `true`. */
    fun clouds(): String = read(CLOUDS)?.trim('"')?.takeIf { it in listOf("false", "fast", "true") } ?: "true"

    fun setClouds(value: String) = apply(mapOf(CLOUDS to quote(value)))

    fun set(key: String, value: Any) = apply(mapOf(key to render(value)))

    /** Writes the values (null removes the key, so the game falls back to its default). */
    @Synchronized
    private fun apply(changes: Map<String, String?>) {
        runCatching {
            val canWriteOptions = optionsReady()
            changes.entries.groupBy { fileFor(it.key) }.forEach { (file, entries) ->
                if (file == optionsFile && !canWriteOptions) return@forEach
                edit(file, entries.associate { it.key to it.value })
            }
            bumpRevision()
        }
    }

    private fun edit(file: File, changes: Map<String, String?>) {
        val lines = if (file.isFile) file.readLines().toMutableList() else mutableListOf()
        for ((key, value) in changes) {
            val index = lines.indexOfFirst { it.startsWith("$key:") }
            when {
                value == null -> if (index >= 0) lines.removeAt(index)
                index >= 0 -> lines[index] = "$key:$value"
                else -> lines += "$key:$value"
            }
        }
        file.parentFile?.mkdirs()
        val temp = File(file.parentFile, file.name + ".tmp")
        temp.writeText(lines.joinToString("\n", postfix = "\n"))
        if (!temp.renameTo(file)) {
            file.writeText(temp.readText())
            temp.delete()
        }
    }

    /** The preset last applied from here, or null once a setting was changed by hand. The game reads a name it doesn't know as Custom. */
    fun activePreset(): Preset? = read(HORIZON_PRESET)?.let { name -> Preset.entries.firstOrNull { it.name.lowercase() == name } }

    /** A setting changed by hand leaves the preset as "custom", as the game's own screens do. */
    fun customize() = apply(mapOf(HORIZON_PRESET to "custom", GRAPHICS_PRESET to quote("custom")))

    fun applyPreset(preset: Preset) {
        val v = when (preset) {
            Preset.BATTERY -> Values(6, 5, 60, 2, "false", 0.5, false, 0, 0, 3, false, true, true, false, 2048, false)
            Preset.PERFORMANCE -> Values(8, 6, 120, 2, "false", 0.5, false, 0, 0, 3, false, true, true, true, 2048, false)
            Preset.BALANCED -> Values(12, 8, 120, 1, "fast", 0.75, true, 1, 2, 5, true, true, true, true, 0, false)
            Preset.QUALITY -> Values(16, 12, 120, 0, "true", 1.0, true, 2, 4, 10, true, true, false, true, 0, false)
        }
        val name = preset.name.lowercase()
        apply(
            mapOf(
                RENDER_DISTANCE to render(v.renderDistance),
                SIMULATION_DISTANCE to render(v.simulationDistance),
                MAX_FPS to render(v.maxFps),
                PARTICLES to render(v.particles),
                CLOUDS to quote(v.clouds),
                ENTITY_DISTANCE to render(v.entityDistance),
                ENTITY_SHADOWS to render(v.entityShadows),
                BIOME_BLEND to render(v.biomeBlend),
                MIPMAPS to render(v.mipmaps),
                WEATHER_RADIUS to render(v.weatherRadius),
                CUTOUT_LEAVES to render(v.cutoutLeaves),
                GRAPHICS_PRESET to quote("custom"),
                CAVE_CULLING to render(v.caveCulling),
                ENTITY_CULLING to render(v.entityCulling),
                ANIMATED_TEXTURES to render(v.animatedTextures),
                UPLOAD_BUDGET to render(v.uploadBudget),
                CHUNK_UPDATES to "0",
                FXAA to render(v.antiAliasing),
                TAA to render(v.antiAliasing),
                LOD_DISTANCE to "0",
                HORIZON_PRESET to name,
            ),
        )
    }

    /** Removes every setting managed here: the game uses its own defaults again. */
    fun reset() = apply((optionKeys + graphicsKeys).associateWith { null })

    private val revisionFile get() = File(HorizonManager.homeDir, "performance-revision")

    /**
     * Counts the launcher's own changes, so a game that is already running (prewarmed) is started again to read them.
     * Changes made inside the game are not counted: they must not close a game that is open on a world.
     */
    fun stamp(): String = runCatching { revisionFile.readText().trim() }.getOrDefault("")

    private fun bumpRevision() {
        val next = (stamp().toLongOrNull() ?: 0L) + 1
        revisionFile.parentFile?.mkdirs()
        revisionFile.writeText(next.toString())
    }

    private class Values(
        val renderDistance: Int,
        val simulationDistance: Int,
        val maxFps: Int,
        val particles: Int,
        val clouds: String,
        val entityDistance: Double,
        val entityShadows: Boolean,
        val biomeBlend: Int,
        val mipmaps: Int,
        val weatherRadius: Int,
        val cutoutLeaves: Boolean,
        val caveCulling: Boolean,
        val entityCulling: Boolean,
        val animatedTextures: Boolean,
        val uploadBudget: Int,
        val antiAliasing: Boolean,
    )
}
