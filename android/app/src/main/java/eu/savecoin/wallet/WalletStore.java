package eu.savecoin.wallet;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * Stores the wallet in SharedPreferences. The P-521 private scalar is sealed
 * with an AES-256-GCM key held in the Android Keystore, so a backup of the
 * preference file alone cannot spend coins. Users still must export the wallet
 * before uninstalling the app.
 */
public final class WalletStore {
    private static final String PREFS = "svc_wallet";
    private static final String KEY_ALIAS = "svc-wallet-key";
    private static final String KEY_SECRET = "secret_ct";
    private static final String KEY_IV = "secret_iv";
    private static final String KEY_NAME = "name";
    private static final String KEY_ADDRESS = "address";
    private static final String KEY_PUBLIC = "public_key";
    private static final String KEY_CREATED = "created";
    private static final String KEY_NODE_URL = "node_url";
    private static final String KEY_NODE_TOKEN = "node_token";
    private static final String KEY_CONTACTS = "contacts";
    private static final String KEY_WATCH_ADDRESS = "watch_address";
    private static final String KEY_WATCH_PUBLIC = "watch_public_key";
    private static final String KEY_MINING_ENABLED = "mining_enabled";
    private static final String KEY_MINER_ADDRESS = "miner_address";
    private static final String KEY_BG_CONSENT = "background_consent";
    private static final String KEY_NODE_MIGRATION_V7 = "node_migration_v7_done";
    public static final String EMBEDDED_NODE_URL = "http://127.0.0.1:9500";
    private static final int MAX_CONTACTS = 200;

    /** A saved recipient. Only the address is needed to pay; no private keys here. */
    public static final class Contact {
        public final String name;
        public final String address;

        public Contact(String name, String address) {
            this.name = name;
            this.address = address;
        }
    }

    private final Context context;
    private final SharedPreferences prefs;

    public WalletStore(Context context) {
        this.context = context.getApplicationContext();
        this.prefs = this.context.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
    }

    public boolean hasWallet() {
        return prefs.contains(KEY_SECRET) && prefs.contains(KEY_IV);
    }

    public SvcWallet load() throws Exception {
        if (!hasWallet()) {
            return null;
        }
        String secret = decrypt(prefs.getString(KEY_SECRET, ""), prefs.getString(KEY_IV, ""));
        SvcWallet wallet = SvcWallet.fromSecret(secret, prefs.getString(KEY_NAME, "android"));
        String address = prefs.getString(KEY_ADDRESS, "");
        if (!address.isEmpty() && !address.equals(wallet.getAddress())) {
            throw new IllegalStateException("stored wallet address does not match its key");
        }
        return wallet;
    }

    public void save(SvcWallet wallet) throws Exception {
        String[] sealed = encrypt(wallet.getSecret());
        prefs.edit()
                .putString(KEY_SECRET, sealed[0])
                .putString(KEY_IV, sealed[1])
                .putString(KEY_NAME, wallet.getName())
                .putString(KEY_ADDRESS, wallet.getAddress())
                .putString(KEY_PUBLIC, wallet.getPublicKey())
                .putLong(KEY_CREATED, wallet.getCreated())
                .remove(KEY_WATCH_ADDRESS)
                .remove(KEY_WATCH_PUBLIC)
                .apply();
    }

    /**
     * Remove the sealed spending key but keep the address and public key as a
     * watch-only sender, so this device can monitor balance and prepare
     * unsigned transfers for an air-gapped signer.
     */
    public void forgetKey() {
        String address = prefs.getString(KEY_ADDRESS, "");
        String publicKey = prefs.getString(KEY_PUBLIC, "");
        SharedPreferences.Editor editor = prefs.edit()
                .remove(KEY_SECRET)
                .remove(KEY_IV)
                .remove(KEY_NAME)
                .remove(KEY_CREATED);
        if (SvcWallet.isValidAddress(address) && publicKey.length() == 134) {
            editor.putString(KEY_WATCH_ADDRESS, address);
            editor.putString(KEY_WATCH_PUBLIC, publicKey);
            editor.remove(KEY_ADDRESS);
            editor.remove(KEY_PUBLIC);
        }
        editor.apply();
    }

    public void clear() {
        prefs.edit()
                .remove(KEY_SECRET)
                .remove(KEY_IV)
                .remove(KEY_NAME)
                .remove(KEY_ADDRESS)
                .remove(KEY_PUBLIC)
                .remove(KEY_CREATED)
                .remove(KEY_WATCH_ADDRESS)
                .remove(KEY_WATCH_PUBLIC)
                .apply();
    }

    public String getNodeUrl() {
        return prefs.getString(KEY_NODE_URL, "http://127.0.0.1:9500");
    }

    public void setNodeUrl(String url) {
        prefs.edit().putString(KEY_NODE_URL, url.trim()).apply();
    }

    public String getNodeToken() {
        return prefs.getString(KEY_NODE_TOKEN, "");
    }

    public void setNodeToken(String token) {
        prefs.edit().putString(KEY_NODE_TOKEN, token.trim()).apply();
    }

    /**
     * Upgrades from 0.6.x persisted the public payment node URL
     * (https://node.savecoin.eu) as the default. 0.7.0 runs an embedded node,
     * so migrate that stale default to loopback exactly once. Afterwards any
     * URL the user explicitly saves is respected.
     */
    public void migrateLegacyNodeUrlToEmbedded() {
        if (prefs.getBoolean(KEY_NODE_MIGRATION_V7, false)) {
            return;
        }
        SharedPreferences.Editor editor = prefs.edit();
        String url = prefs.getString(KEY_NODE_URL, EMBEDDED_NODE_URL);
        if (url != null && isPublicDefaultHost(url)) {
            editor.putString(KEY_NODE_URL, EMBEDDED_NODE_URL);
        }
        editor.putBoolean(KEY_NODE_MIGRATION_V7, true).apply();
    }

    private static boolean isPublicDefaultHost(String url) {
        String host = url.trim().toLowerCase(Locale.ROOT);
        int scheme = host.indexOf("://");
        if (scheme >= 0) {
            host = host.substring(scheme + 3);
        }
        int slash = host.indexOf('/');
        if (slash >= 0) {
            host = host.substring(0, slash);
        }
        int colon = host.indexOf(':');
        if (colon >= 0) {
            host = host.substring(0, colon);
        }
        return "node.savecoin.eu".equals(host) || "www.savecoin.eu".equals(host);
    }

    public boolean isMiningEnabled() {
        return prefs.getBoolean(KEY_MINING_ENABLED, false);
    }

    public void setMiningEnabled(boolean enabled) {
        prefs.edit().putBoolean(KEY_MINING_ENABLED, enabled).apply();
    }

    public String getMinerAddress() {
        return prefs.getString(KEY_MINER_ADDRESS, "");
    }

    public void setMinerAddress(String address) {
        prefs.edit().putString(KEY_MINER_ADDRESS, address == null ? "" : address.trim()).apply();
    }

    public boolean hasBackgroundConsent() {
        return prefs.getBoolean(KEY_BG_CONSENT, false);
    }

    public void setBackgroundConsent(boolean allowed) {
        prefs.edit().putBoolean(KEY_BG_CONSENT, allowed).apply();
    }

    public String getWatchAddress() {
        return prefs.getString(KEY_WATCH_ADDRESS, "");
    }

    public String getWatchPublicKey() {
        return prefs.getString(KEY_WATCH_PUBLIC, "");
    }

    public List<Contact> getContacts() {
        String raw = prefs.getString(KEY_CONTACTS, "[]");
        List<Contact> result = new ArrayList<>();
        try {
            JSONArray array = new JSONArray(raw);
            for (int i = 0; i < array.length() && result.size() < MAX_CONTACTS; i++) {
                JSONObject item = array.optJSONObject(i);
                if (item == null) {
                    continue;
                }
                String address = item.optString("address", "").toLowerCase(Locale.ROOT);
                String name = item.optString("name", "");
                if (SvcWallet.isValidAddress(address)) {
                    result.add(new Contact(safeName(name), address));
                }
            }
        } catch (JSONException ignored) {
            // Corrupted contact cache: start empty rather than failing launch.
        }
        result.sort(java.util.Comparator.comparing((Contact c) -> c.name)
                .thenComparing(c -> c.address));
        return result;
    }

    /** Replace the address book, deduplicating by address and capping its size. */
    public void setContacts(List<Contact> contacts) {
        JSONArray array = new JSONArray();
        java.util.LinkedHashMap<String, String> entries = new java.util.LinkedHashMap<>();
        for (Contact contact : contacts) {
            if (contact == null || !SvcWallet.isValidAddress(contact.address)) {
                continue;
            }
            String name = safeName(contact.name);
            String previous = entries.get(contact.address);
            if (previous == null || previous.isEmpty()) {
                entries.put(contact.address, name);
            }
            if (entries.size() >= MAX_CONTACTS) {
                break;
            }
        }
        for (java.util.Map.Entry<String, String> entry : entries.entrySet()) {
            JSONObject item = new JSONObject();
            try {
                item.put("name", entry.getValue());
                item.put("address", entry.getKey());
            } catch (JSONException ignored) {
                // Cannot fail for string values.
            }
            array.put(item);
        }
        prefs.edit().putString(KEY_CONTACTS, array.toString()).apply();
    }

    private static String safeName(String name) {
        if (name == null) {
            return "";
        }
        String clean = name.trim();
        if (clean.length() > 64) {
            clean = clean.substring(0, 64);
        }
        StringBuilder out = new StringBuilder(clean.length());
        for (int i = 0; i < clean.length(); i++) {
            char ch = clean.charAt(i);
            if (!Character.isISOControl(ch)) {
                out.append(ch);
            }
        }
        return out.toString().trim();
    }

    private SecretKey key() throws Exception {
        KeyStore keyStore = KeyStore.getInstance("AndroidKeyStore");
        keyStore.load(null);
        if (!keyStore.containsAlias(KEY_ALIAS)) {
            KeyGenerator generator = KeyGenerator.getInstance(
                    KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
            generator.init(new KeyGenParameterSpec.Builder(
                    KEY_ALIAS,
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256)
                    .build());
            generator.generateKey();
        }
        KeyStore.SecretKeyEntry entry = (KeyStore.SecretKeyEntry) keyStore.getEntry(KEY_ALIAS, null);
        return entry.getSecretKey();
    }

    private String[] encrypt(String plaintext) throws Exception {
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.ENCRYPT_MODE, key());
        byte[] ciphertext = cipher.doFinal(plaintext.getBytes(StandardCharsets.UTF_8));
        return new String[]{
                Base64.encodeToString(ciphertext, Base64.NO_WRAP),
                Base64.encodeToString(cipher.getIV(), Base64.NO_WRAP)
        };
    }

    private String decrypt(String ciphertext, String iv) throws Exception {
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.DECRYPT_MODE, key(),
                new GCMParameterSpec(128, Base64.decode(iv, Base64.NO_WRAP)));
        byte[] plaintext = cipher.doFinal(Base64.decode(ciphertext, Base64.NO_WRAP));
        return new String(plaintext, StandardCharsets.UTF_8);
    }
}
