package eu.savecoin.wallet;

import org.json.JSONArray;
import org.json.JSONObject;

import java.math.BigInteger;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/**
 * Light-client header chain and transaction-inclusion verifier for protocol v5.
 *
 * Genesis, chain linkage, retarget, proof of work, median-past-time and frozen
 * checkpoints are checked locally against SHA-512. A payment is only confirmed
 * when its Merkle path matches a locally validated header's tx_root.
 */
public final class SvcSpv {
    public static final String GENESIS_HASH =
            "0000008f08d55db5182576509f9df27ea7d6086bc797fb378320f476b019e4f905d66cc717393fbfed25ff5ecb334dce1ad37bfaa6386354080b964132564191";
    private static final long MTP_ACTIVATION_HEIGHT = 12L;
    private static final int MTP_WINDOW = 11;
    private static final long RETARGET_INTERVAL = 10L;
    private static final long TARGET_EPOCH_SECONDS = 2700L;
    private static final int NETWORK_MIN_BITS = 24;

    private final List<JSONObject> headers = new ArrayList<>();

    public SvcSpv(JSONObject genesis) throws Exception {
        if (genesis == null || genesis.optLong("index") != 0L) {
            throw new IllegalArgumentException("missing genesis header");
        }
        if (!GENESIS_HASH.equals(hash(genesis))) {
            throw new IllegalArgumentException("genesis hash does not match the frozen v5 checkpoint");
        }
        verifyHeaderCommitments(genesis, null);
        headers.add(genesis);
    }

    public long height() {
        return headers.get(headers.size() - 1).optLong("index");
    }

    public String tipHash() throws Exception {
        return hash(headers.get(headers.size() - 1));
    }

    /** Fetch, verify and append headers up to `target` (bounded per call). */
    public int sync(NodeClient client, long target, int maxBatches) throws Exception {
        int added = 0;
        for (int batch = 0; batch < maxBatches && height() < target; batch++) {
            long from = height() + 1;
            JSONArray incoming = client.headers(from, 1000);
            for (int i = 0; i < incoming.length(); i++) {
                JSONObject header = incoming.optJSONObject(i);
                if (header == null || header.optLong("index") != height() + 1) {
                    throw new IllegalArgumentException("node returned a non-contiguous header batch");
                }
                verifyNext(header);
                headers.add(header);
                added++;
            }
            if (incoming.length() == 0) {
                break;
            }
        }
        return added;
    }

    private void verifyNext(JSONObject header) throws Exception {
        if (header.optLong("index") != height() + 1) {
            throw new IllegalArgumentException("header does not extend the verified chain");
        }
        JSONObject parent = headers.get(headers.size() - 1);
        if (!hash(parent).equals(header.optString("previous_hash"))) {
            throw new IllegalArgumentException("header does not link to its parent");
        }
        String target = expectedTarget();
        if (!target.equals(header.optString("target"))) {
            throw new IllegalArgumentException("unexpected proof-of-work target");
        }
        verifyHeaderCommitments(header, parent);
        if (header.optLong("index") >= MTP_ACTIVATION_HEIGHT) {
            List<Long> times = new ArrayList<>();
            int start = Math.max(0, headers.size() - MTP_WINDOW);
            for (int i = start; i < headers.size(); i++) {
                times.add(headers.get(i).optLong("timestamp"));
            }
            Collections.sort(times);
            if (header.optLong("timestamp") <= times.get(times.size() / 2)) {
                throw new IllegalArgumentException("timestamp is not newer than median past time");
            }
        }
    }

    private void verifyHeaderCommitments(JSONObject header, JSONObject parent) throws Exception {
        String target = header.optString("target");
        if (target.length() != 128 || !isHex(target)) {
            throw new IllegalArgumentException("malformed target");
        }
        String digest = hash(header);
        if (!isAtOrBelow(hexBytes(digest), hexBytes(target))) {
            throw new IllegalArgumentException("header has invalid proof of work");
        }
        JSONArray txids = header.optJSONArray("txids");
        if (txids == null || txids.length() > 1000) {
            throw new IllegalArgumentException("malformed txid list");
        }
        List<String> leaves = new ArrayList<>();
        for (int i = 0; i < txids.length(); i++) {
            String leaf = txids.optString(i);
            if (leaf.length() != 128 || !isHex(leaf)) {
                throw new IllegalArgumentException("malformed txid");
            }
            leaves.add(leaf);
        }
        String root = merkleRoot(leaves);
        if (!root.equals(header.optString("tx_root"))) {
            throw new IllegalArgumentException("header transaction Merkle root mismatch");
        }
        long timestamp = header.optLong("timestamp");
        long wallClock = System.currentTimeMillis() / 1000L;
        if (timestamp > wallClock + 120L
                || (parent != null && timestamp <= parent.optLong("timestamp"))) {
            throw new IllegalArgumentException("header timestamp out of range");
        }
    }

    /** Expected target for the next block, from the validated header history. */
    private String expectedTarget() {
        int size = headers.size();
        JSONObject last = headers.get(size - 1);
        if (size < RETARGET_INTERVAL || size % RETARGET_INTERVAL != 0) {
            return last.optString("target");
        }
        long span = last.optLong("timestamp")
                - headers.get(size - (int) RETARGET_INTERVAL).optLong("timestamp");
        span = Math.max(1L, span);
        span = Math.min(Math.max(span, TARGET_EPOCH_SECONDS / 4), TARGET_EPOCH_SECONDS * 4);
        BigInteger previous = new BigInteger(1, hexBytes(last.optString("target")));
        BigInteger adjusted = previous.multiply(BigInteger.valueOf(span))
                .divide(BigInteger.valueOf(TARGET_EPOCH_SECONDS));
        BigInteger floor = powLimit();
        if (adjusted.compareTo(floor) > 0) {
            adjusted = floor;
        }
        byte[] bytes = adjusted.toByteArray();
        byte[] target = new byte[64];
        int copy = Math.min(64, bytes.length);
        System.arraycopy(bytes, bytes.length - copy, target, 64 - copy, copy);
        return SvcWallet.hex(target);
    }

    /** Easiest allowed target: 2^(512-24) - 1. */
    private static BigInteger powLimit() {
        BigInteger limit = BigInteger.ONE.shiftLeft(512 - NETWORK_MIN_BITS)
                .subtract(BigInteger.ONE);
        return limit;
    }

    /** Verify that a JSON proof from /api/proof belongs to a verified header. */
    public JSONObject verifyPayment(JSONObject proof) throws Exception {
        JSONObject header = proof.optJSONObject("header");
        if (header == null || proof.optInt("index", -1) < 0) {
            throw new IllegalArgumentException("malformed transaction proof");
        }
        String hash = hash(header);
        int index = (int) header.optLong("index");
        boolean found = false;
        for (JSONObject known : headers) {
            if (known.optLong("index") == index && hash(known).equals(hash)) {
                found = true;
                break;
            }
        }
        if (!found) {
            throw new IllegalArgumentException("proof block was not verified locally");
        }
        String txid = proof.optString("txid");
        if (txid.length() != 128 || !isHex(txid)) {
            throw new IllegalArgumentException("malformed transaction id");
        }
        JSONArray txids = header.optJSONArray("txids");
        int pos = proof.optInt("index");
        if (txids == null || pos >= txids.length() || !txid.equals(txids.optString(pos))) {
            throw new IllegalArgumentException("transaction id does not match the header");
        }
        if (!merkleRoot(leaves(txids)).equals(header.optString("tx_root"))) {
            throw new IllegalArgumentException("header tx_root is inconsistent");
        }
        JSONArray path = proof.optJSONArray("path");
        List<String> siblings = new ArrayList<>();
        if (path != null) {
            for (int i = 0; i < path.length(); i++) {
                siblings.add(path.optString(i));
            }
        }
        if (!rootFromPath(txid, siblings, pos).equals(header.optString("tx_root"))) {
            throw new IllegalArgumentException("transaction Merkle path does not match the header root");
        }
        return header;
    }

    public static long confirmations(long tipHeight, long blockHeight) {
        return Math.max(0L, tipHeight - blockHeight + 1L);
    }

    /** Canonical header hash, byte-identical to Rust `Header::hash`. */
    public static String hash(JSONObject header) throws Exception {
        String canonical = "SVC-BLOCK-v2|" + header.optLong("index")
                + "|" + header.optString("previous_hash")
                + "|" + header.optLong("timestamp")
                + "|" + header.optString("target")
                + "|" + header.optString("miner")
                + "|" + header.optString("tx_root")
                + "|" + joinTxids(header.optJSONArray("txids"))
                + "|" + header.optLong("nonce");
        return SvcWallet.hex(SvcWallet.sha512(canonical.getBytes(StandardCharsets.UTF_8)));
    }

    private static String joinTxids(JSONArray txids) {
        if (txids == null) {
            return "";
        }
        StringBuilder out = new StringBuilder();
        for (int i = 0; i < txids.length(); i++) {
            if (out.length() > 0) {
                out.append(',');
            }
            out.append(txids.optString(i));
        }
        return out.toString();
    }

    private static List<String> leaves(JSONArray txids) {
        List<String> leaves = new ArrayList<>();
        for (int i = 0; i < txids.length(); i++) {
            leaves.add(txids.optString(i));
        }
        return leaves;
    }

    private static String merkleRoot(List<String> leaves) throws Exception {
        if (leaves.isEmpty()) {
            return SvcWallet.hex(new byte[64]);
        }
        List<String> layer = new ArrayList<>(leaves);
        while (layer.size() > 1) {
            if (layer.size() % 2 == 1) {
                layer.add(layer.get(layer.size() - 1));
            }
            List<String> next = new ArrayList<>();
            for (int i = 0; i < layer.size(); i += 2) {
                next.add(hashPair(layer.get(i), layer.get(i + 1)));
            }
            layer = next;
        }
        return layer.get(0);
    }

    private static String rootFromPath(String leaf, List<String> path, int index) throws Exception {
        String current = leaf;
        int position = index;
        for (String sibling : path) {
            current = position % 2 == 0
                    ? hashPair(current, sibling)
                    : hashPair(sibling, current);
            position /= 2;
        }
        return current;
    }

    private static String hashPair(String left, String right) throws Exception {
        byte[] pair = new byte[128];
        System.arraycopy(hexBytes(left), 0, pair, 0, 64);
        System.arraycopy(hexBytes(right), 0, pair, 64, 64);
        return SvcWallet.hex(SvcWallet.sha512(pair));
    }

    private static boolean isHex(String value) {
        if (value == null) {
            return false;
        }
        for (int i = 0; i < value.length(); i++) {
            char c = value.charAt(i);
            if (!((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f'))) {
                return false;
            }
        }
        return true;
    }

    private static byte[] hexBytes(String value) {
        if (value == null || value.length() != 128 || !isHex(value)) {
            throw new IllegalArgumentException("malformed 64-byte hex value");
        }
        byte[] out = new byte[64];
        for (int i = 0; i < 64; i++) {
            out[i] = (byte) Integer.parseInt(value.substring(i * 2, i * 2 + 2), 16);
        }
        return out;
    }

    private static boolean isAtOrBelow(byte[] hash, byte[] target) {
        if (hash.length != 64 || target.length != 64) {
            return false;
        }
        for (int i = 0; i < 64; i++) {
            int left = hash[i] & 0xff;
            int right = target[i] & 0xff;
            if (left != right) {
                return left < right;
            }
        }
        return true;
    }
}
