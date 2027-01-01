package dev.syncclip

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.nio.file.Files
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
import java.util.UUID

/** Registry metadata contains display names and opaque ids only. Device and
 * vault files stay together, including SQLite WAL and private CAS shards. */
class ProfileStore(private val filesDir: File) {
    constructor(context: Context) : this(context.applicationContext.filesDir)

    data class Profile(val id: String, val name: String, val home: File)
    private data class Registry(val active: String, val profiles: List<Profile>)
    private val root = File(filesDir, "profiles")
    private val registry = File(filesDir, "profiles.json")

    fun list(): List<Profile> = synchronized(lock) { read().profiles }
    fun active(): Profile = synchronized(lock) { read().let { r -> r.profiles.single { it.id == r.active } } }

    fun create(name: String): Profile = synchronized(lock) {
        val state = read()
        val profile = profile(UUID.randomUUID().toString(), name)
        privateDirectory(profile.home)
        write(state.copy(profiles = state.profiles + profile))
        profile
    }

    fun rename(id: String, name: String): Profile = synchronized(lock) {
        val state = read()
        require(state.profiles.any { it.id == id })
        val changed = profile(id, name)
        write(state.copy(profiles = state.profiles.map { if (it.id == id) changed else it }))
        changed
    }

    /** Engine.switchProfile retires active leases before changing this pointer. */
    fun switchTo(id: String): Profile = synchronized(lock) {
        val state = read()
        val next = state.profiles.single { it.id == id }
        check(next.home.isDirectory)
        if (state.active != id) write(state.copy(active = id))
        next
    }

    fun delete(id: String): Boolean = synchronized(lock) {
        val state = read()
        if (state.active == id) return false
        val old = state.profiles.singleOrNull { it.id == id } ?: return false
        check(!Files.isSymbolicLink(old.home.toPath()))
        write(state.copy(profiles = state.profiles - old))
        // java.nio does not follow symbolic links by default.
        if (old.home.exists()) Files.walk(old.home.toPath()).use { stream ->
            stream.sorted(Comparator.reverseOrder()).forEach { Files.delete(it) }
        }
        DeviceKey.removeProfile(id)
        true
    }

    private fun profile(id: String, name: String): Profile {
        require(id == DEFAULT || UUID.fromString(id).toString() == id)
        val title = name.trim()
        require(title.length in 1..80 && title.none(Char::isISOControl))
        return Profile(id, title, File(root, id))
    }

    private fun read(): Registry {
        if (!registry.exists()) {
            privateDirectory(root)
            val first = profile(DEFAULT, "Default")
            val old = File(filesDir, "engine")
            if (old.exists()) {
                check(old.isDirectory && !Files.isSymbolicLink(old.toPath()) && !first.home.exists())
                Files.move(old.toPath(), first.home.toPath(), ATOMIC_MOVE)
            }
            // Also covers restart between the directory rename and registry commit.
            privateDirectory(first.home)
            return Registry(DEFAULT, listOf(first)).also(::write)
        }
        val value = JSONObject(registry.readText())
        val rows = value.getJSONArray("profiles")
        val profiles = List(rows.length()) { i ->
            val row = rows.getJSONObject(i)
            profile(row.getString("id"), row.getString("name"))
        }
        val active = value.getString("active")
        check(profiles.map { it.id }.distinct().size == profiles.size && profiles.any { it.id == active })
        return Registry(active, profiles)
    }

    private fun write(state: Registry) {
        val rows = JSONArray()
        state.profiles.forEach { rows.put(JSONObject().put("id", it.id).put("name", it.name)) }
        val data = JSONObject().put("active", state.active).put("profiles", rows).toString()
        val tmp = File.createTempFile("profiles-", ".tmp", filesDir)
        try {
            tmp.outputStream().use { it.write(data.toByteArray()); it.fd.sync() }
            Files.move(tmp.toPath(), registry.toPath(), ATOMIC_MOVE, java.nio.file.StandardCopyOption.REPLACE_EXISTING)
        } finally { tmp.delete() }
    }

    private fun privateDirectory(dir: File) {
        check(!Files.isSymbolicLink(dir.toPath()) && (dir.isDirectory || dir.mkdir()))
        // sc_storage::private_dir verifies 0700 on every open.
        check(dir.setReadable(false, false) && dir.setReadable(true, true))
        check(dir.setWritable(false, false) && dir.setWritable(true, true))
        check(dir.setExecutable(false, false) && dir.setExecutable(true, true))
    }

    companion object {
        const val DEFAULT = "default"
        private val lock = Any()
    }
}
