package eu.savecoin.wallet;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;

import java.nio.charset.StandardCharsets;
import java.security.KeyStore;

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
                .apply();
    }

    public void clear() {
        prefs.edit()
                .remove(KEY_SECRET)
                .remove(KEY_IV)
                .remove(KEY_NAME)
                .remove(KEY_ADDRESS)
                .remove(KEY_PUBLIC)
                .remove(KEY_CREATED)
                .apply();
    }

    public String getNodeUrl() {
        return prefs.getString(KEY_NODE_URL, "https://node.savecoin.eu");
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
