package app.stripes

import android.content.Context
import android.content.SharedPreferences
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.Base64
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import java.security.GeneralSecurityException
import java.security.KeyStore
import java.security.ProviderException
import java.security.UnrecoverableKeyException
import java.util.UUID
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * A PC this phone is paired with. `addresses` are those from the code, then NAME.local, which still works
 * on the same Wi-Fi after the router has given the PC a new address and after the user has renamed it here.
 */
data class Pc(val id: String, val name: String, val port: Int, val addresses: List<String>)

/** The list in SharedPreferences; each key encrypted by a key in the Android Keystore. No backup. */
class Store(context: Context) {
    private class Entry(val pc: Pc, val sealed: String)

    private val saved: SharedPreferences =
        context.applicationContext.getSharedPreferences("pcs", Context.MODE_PRIVATE)

    val pcs: List<Pc> get() = entries().map { it.pc }

    /** The PC that was opened last. */
    var last: String?
        get() = saved.getString("last", null)
        set(v) = saved.edit().putString("last", v).apply()

    fun find(id: String): Pc? = entries().find { it.pc.id == id }?.pc

    /**
     * Saves what `Native.parse` returned. The same key means the same PC: it is updated and keeps the name
     * the user may have chosen. Throws if the phone cannot store the key.
     */
    fun add(code: Array<String>): Pc {
        val key = bytes(code[KEY])
        val known = entries().find { open(it)?.contentEquals(key) == true }
        return put(code, key, known?.pc)
    }

    /** Like `add`, but `id` gets the new key. */
    fun replace(id: String, code: Array<String>): Pc = put(code, bytes(code[KEY]), find(id))

    /**
     * A saved PC with the same computer name but another key. That can be a coincidence, so ask the user.
     */
    fun lookalike(code: Array<String>): Pc? {
        val all = entries()
        val same = all.filter { e -> e.pc.addresses.any { it.equals(local(code), ignoreCase = true) } }
        if (same.isEmpty()) return null
        val key = bytes(code[KEY])
        if (all.any { open(it)?.contentEquals(key) == true }) return null
        val addresses = code.drop(ADDRESSES)
        return (same.find { e -> e.pc.addresses.any { it in addresses } } ?: same.first()).pc
    }

    fun rename(id: String, name: String) =
        save(entries().map { if (it.pc.id == id) Entry(it.pc.copy(name = name), it.sealed) else it })

    fun remove(id: String) = save(entries().filter { it.pc.id != id })

    /** null if the Keystore no longer has it. */
    fun key(id: String): ByteArray? = entries().find { it.pc.id == id }?.let(::open)

    private fun put(code: Array<String>, key: ByteArray, known: Pc?): Pc {
        val addresses = code.drop(ADDRESSES) + local(code)
        val port = code[PORT].toInt()
        val pc = known?.copy(port = port, addresses = addresses)
            ?: Pc(UUID.randomUUID().toString(), code[NAME], port, addresses)
        val entry = Entry(pc, seal(pc.id, key))
        key.fill(0)
        val all = entries()
        save(if (known == null) all + entry else all.map { if (it.pc.id == pc.id) entry else it })
        return pc
    }

    // The list

    private fun entries(): List<Entry> {
        val text = saved.getString("list", null) ?: return emptyList()
        return try {
            val list = JSONArray(text)
            List(list.length()) { i ->
                val o = list.getJSONObject(i)
                val a = o.getJSONArray("addresses")
                Entry(
                    Pc(o.getString("id"), o.getString("name"), o.getInt("port"), List(a.length(), a::getString)),
                    o.getString("key"),
                )
            }
        } catch (_: JSONException) {
            emptyList()
        }
    }

    private fun save(all: List<Entry>) {
        val list = JSONArray()
        for (e in all) {
            list.put(
                JSONObject().put("id", e.pc.id).put("name", e.pc.name).put("port", e.pc.port)
                    .put("addresses", JSONArray(e.pc.addresses)).put("key", e.sealed)
            )
        }
        saved.edit().putString("list", list.toString()).apply()
    }

    // The keys. Each is tied to its entry: swapped entries do not decrypt.

    private fun seal(id: String, key: ByteArray): String {
        val cipher = Cipher.getInstance(AES)
        try {
            cipher.init(Cipher.ENCRYPT_MODE, secret() ?: newSecret())
        } catch (e: GeneralSecurityException) {
            // Only if the phone says that the old one is lost for good.
            if (e !is KeyPermanentlyInvalidatedException && e !is UnrecoverableKeyException) throw e
            cipher.init(Cipher.ENCRYPT_MODE, newSecret())
        }
        cipher.updateAAD(id.toByteArray())
        val text = cipher.doFinal(key)
        return Base64.encodeToString(cipher.iv + text, Base64.NO_WRAP)
    }

    private fun open(e: Entry): ByteArray? = try {
        val data = Base64.decode(e.sealed, Base64.NO_WRAP)
        val cipher = Cipher.getInstance(AES)
        cipher.init(Cipher.DECRYPT_MODE, secret(), GCMParameterSpec(128, data, 0, IV))
        cipher.updateAAD(e.pc.id.toByteArray())
        cipher.doFinal(data, IV, data.size - IV).takeIf { it.size == 32 }
    } catch (_: GeneralSecurityException) {
        null
    } catch (_: ProviderException) {
        null
    } catch (_: IllegalArgumentException) {
        null
    }

    private fun secret(): SecretKey? =
        KeyStore.getInstance(KEYSTORE).apply { load(null) }.getKey(ALIAS, null) as SecretKey?

    private fun newSecret(): SecretKey {
        val purposes = KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
        val spec = KeyGenParameterSpec.Builder(ALIAS, purposes)
            .setKeySize(256)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .build()
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE).apply { init(spec) }.generateKey()
    }

    private companion object {
        // Places in what `Native.parse` returns
        const val NAME = 0
        const val PORT = 1
        const val KEY = 2
        const val ADDRESSES = 3

        const val KEYSTORE = "AndroidKeyStore"
        const val ALIAS = "pairing"
        const val AES = "AES/GCM/NoPadding"
        const val IV = 12

        fun local(code: Array<String>) = "${code[NAME]}.local"

        fun bytes(hex: String) = ByteArray(hex.length / 2) { hex.substring(2 * it, 2 * it + 2).toInt(16).toByte() }
    }
}
