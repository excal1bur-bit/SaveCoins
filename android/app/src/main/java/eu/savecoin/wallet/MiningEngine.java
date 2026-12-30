package eu.savecoin.wallet;

import org.json.JSONArray;
import org.json.JSONObject;

import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.Locale;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Process-wide proof-of-work mining loop.
 *
 * <p>It is a singleton rather than an Activity field so the foreground
 * {@link SvcNodeService} can keep mining after the UI is closed; the Android
 * process stays alive while the node service is foregrounded. The Activity
 * registers a lightweight listener only to render status and refresh balances.
 */
public final class MiningEngine {

    public interface Listener {
        void onStatus(String status);

        void onBlockMined(long index, long totalHashes);

        void onStopped(String finalStatus);
    }

    private static final MiningEngine INSTANCE = new MiningEngine();

    public static MiningEngine get() {
        return INSTANCE;
    }

    private final AtomicBoolean running = new AtomicBoolean(false);
    private volatile Thread thread;
    private volatile String status = "Mining stopped.";
    private volatile Listener listener;

    private MiningEngine() {
    }

    public boolean isMining() {
        return running.get();
    }

    public String getStatus() {
        return status;
    }

    public void setListener(Listener listener) {
        this.listener = listener;
        if (listener != null) {
            listener.onStatus(status);
        }
    }

    public void start(final String url, final String token, final String miner) {
        if (!running.compareAndSet(false, true)) {
            return;
        }
        status = "Fetching a mining template …";
        emit(status);
        Thread worker = new Thread(() -> loop(url, token, miner), "svc-miner");
        thread = worker;
        worker.start();
    }

    public void stop() {
        if (running.get()) {
            status = "Stopping after the current hash …";
            emit(status);
        }
        running.set(false);
    }

    private void emit(String text) {
        status = text;
        Listener current = listener;
        if (current != null) {
            current.onStatus(text);
        }
    }

    private void loop(String url, String token, String miner) {
        long totalHashes = 0;
        try {
            while (running.get()) {
                NodeClient client = new NodeClient(url, token);
                JSONObject template;
                try {
                    template = client.template(miner);
                } catch (Exception error) {
                    emit("Waiting for the node: " + error.getMessage());
                    if (!sleepWhileMining(3000)) {
                        break;
                    }
                    continue;
                }
                long index = template.getLong("index");
                byte[] target = hexBytes(template.getString("target"));
                byte[] prefix = canonicalBlockPrefix(template).getBytes(StandardCharsets.UTF_8);
                byte[] buffer = new byte[prefix.length + 20];
                System.arraycopy(prefix, 0, buffer, 0, prefix.length);
                MessageDigest digest = MessageDigest.getInstance("SHA-512");
                long nonce = 0;
                long roundHashes = 0;
                long roundStart = System.currentTimeMillis();
                long lastTipCheck = System.currentTimeMillis();

                boolean found = false;
                boolean stale = false;
                while (running.get()) {
                    int length = prefix.length + writeDecimal(buffer, prefix.length, nonce);
                    digest.update(buffer, 0, length);
                    byte[] hash = digest.digest();
                    roundHashes++;
                    if (isAtOrBelow(hash, target)) {
                        template.put("nonce", nonce);
                        found = true;
                        break;
                    }
                    nonce++;
                    if ((roundHashes & 0x1fff) == 0) {
                        long elapsed = Math.max(1, System.currentTimeMillis() - roundStart);
                        long hashes = totalHashes + roundHashes;
                        long rate = roundHashes * 1000L / elapsed;
                        emit("Mining block #" + index + "\n" + hashes + " hashes · " + rate + " H/s");
                        long now = System.currentTimeMillis();
                        if (now - lastTipCheck >= 5000) {
                            lastTipCheck = now;
                            try {
                                long tipHeight = client.status().optLong("height", index - 1);
                                if (tipHeight >= index) {
                                    emit("Chain advanced to " + tipHeight + "; switching block …");
                                    stale = true;
                                    break;
                                }
                            } catch (Exception ignored) {
                                // Keep mining on transient node errors.
                            }
                        }
                    }
                }
                if (!found && !stale) {
                    break;
                }
                totalHashes += roundHashes;
                if (stale) {
                    continue;
                }
                final long minedHashes = totalHashes;
                emit("Block #" + index + " found, submitting …");
                try {
                    client.submitBlock(template);
                    String mined = "Mined block #" + index + "\n" + minedHashes + " hashes total";
                    emit(mined);
                    Listener current = listener;
                    if (current != null) {
                        current.onBlockMined(index, minedHashes);
                    }
                } catch (Exception error) {
                    String message = String.valueOf(error.getMessage());
                    emit("Block submit: " + message);
                    if (message.toLowerCase(Locale.ROOT).contains("stale")) {
                        continue;
                    }
                    if (!sleepWhileMining(1500)) {
                        break;
                    }
                }
            }
        } catch (Exception error) {
            emit("Mining failed: " + error.getMessage());
        } finally {
            running.set(false);
            String finalStatus = status;
            Listener current = listener;
            if (current != null) {
                current.onStopped(finalStatus);
            }
        }
    }

    private boolean sleepWhileMining(long millis) {
        long deadline = System.currentTimeMillis() + millis;
        while (running.get() && System.currentTimeMillis() < deadline) {
            try {
                Thread.sleep(100);
            } catch (InterruptedException error) {
                return false;
            }
        }
        return running.get();
    }

    /** Everything before the nonce in `Block::canonical`. */
    private static String canonicalBlockPrefix(JSONObject block) {
        JSONArray txs = block.optJSONArray("transactions");
        StringBuilder txids = new StringBuilder();
        if (txs != null) {
            for (int i = 0; i < txs.length(); i++) {
                JSONObject tx = txs.optJSONObject(i);
                if (tx == null) {
                    continue;
                }
                if (txids.length() > 0) {
                    txids.append(',');
                }
                txids.append(transactionId(tx));
            }
        }
        return "SVC-BLOCK-v2|" + block.optLong("index")
                + "|" + block.optString("previous_hash")
                + "|" + block.optLong("timestamp")
                + "|" + block.optString("target")
                + "|" + block.optString("miner")
                + "|" + block.optString("tx_root")
                + "|" + txids + "|";
    }

    private static String transactionId(JSONObject tx) {
        String canonical = SvcWallet.NETWORK + "|" + tx.optString("from")
                + "|" + tx.optString("to")
                + "|" + tx.optLong("amount")
                + "|" + tx.optLong("fee")
                + "|" + tx.optLong("nonce")
                + "|" + tx.optLong("timestamp")
                + "|" + tx.optString("public_key");
        return SvcWallet.hex(SvcWallet.sha512(canonical.getBytes(StandardCharsets.UTF_8)));
    }

    /** Big-endian unsigned comparison: PoW accepts `hash <= target`. */
    private static boolean isAtOrBelow(byte[] hash, byte[] target) {
        if (hash.length != target.length) {
            return false;
        }
        for (int i = 0; i < hash.length; i++) {
            int left = hash[i] & 0xff;
            int right = target[i] & 0xff;
            if (left != right) {
                return left < right;
            }
        }
        return true;
    }

    private static byte[] hexBytes(String hex) {
        if (hex == null || hex.length() % 2 != 0) {
            throw new IllegalArgumentException("invalid hex");
        }
        byte[] bytes = new byte[hex.length() / 2];
        for (int i = 0; i < bytes.length; i++) {
            bytes[i] = (byte) Integer.parseInt(hex.substring(i * 2, i * 2 + 2), 16);
        }
        return bytes;
    }

    private static int writeDecimal(byte[] buffer, int offset, long value) {
        if (value == 0) {
            buffer[offset] = '0';
            return 1;
        }
        long remaining = value;
        int digits = 0;
        while (remaining > 0) {
            digits++;
            remaining /= 10;
        }
        remaining = value;
        for (int i = offset + digits - 1; i >= offset; i--) {
            buffer[i] = (byte) ('0' + (remaining % 10));
            remaining /= 10;
        }
        return digits;
    }
}
