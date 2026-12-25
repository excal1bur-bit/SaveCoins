package eu.savecoin.wallet;

import org.bouncycastle.asn1.x9.X9ECParameters;
import org.bouncycastle.crypto.ec.CustomNamedCurves;
import org.bouncycastle.crypto.params.ECDomainParameters;
import org.bouncycastle.crypto.params.ECPublicKeyParameters;
import org.bouncycastle.crypto.signers.ECDSASigner;
import org.bouncycastle.math.ec.ECPoint;
import org.json.JSONObject;

import java.math.BigInteger;
import java.nio.charset.StandardCharsets;
import java.util.Locale;

/**
 * Air-gapped transfer envelopes. An online, watch-only device prepares an
 * unsigned transfer (QR / text); an offline device holding the P-521 key signs
 * it without contacting a node; an online device broadcasts the signed
 * transaction. The private key never crosses a device boundary.
 *
 * Unsigned envelope:
 *   {"type":"svc-unsigned-tx-v1","from":...,"to":...,"amount":...,"fee":...,
 *    "nonce":...,"timestamp":...,"public_key":...}
 *
 * Signed envelope: the ordinary SaveCoins transaction JSON accepted by
 * POST /api/tx (the unsigned fields plus a 132-hex "signature").
 */
public final class SvcOfflineTx {
    public static final String UNSIGNED_TYPE = "svc-unsigned-tx-v1";
    private static final int SIGNATURE_BYTES = 132;
    private static final int PUBLIC_KEY_HEX = 134;
    private static final int MAX_PAYLOAD = 4096;

    private static final X9ECParameters CURVE = CustomNamedCurves.getByName("secp521r1");
    private static final ECDomainParameters DOMAIN = new ECDomainParameters(
            CURVE.getCurve(), CURVE.getG(), CURVE.getN(), CURVE.getH());

    private SvcOfflineTx() {
    }

    public static JSONObject unsigned(String from, String publicKey, String to,
                                      long amount, long fee, long nonce, long timestamp)
            throws Exception {
        if (!SvcWallet.isValidAddress(from)) {
            throw new IllegalArgumentException("invalid sender address");
        }
        if (!addressFromPublicKey(publicKey).equals(from)) {
            throw new IllegalArgumentException("public key does not match sender address");
        }
        JSONObject tx = new JSONObject();
        tx.put("type", UNSIGNED_TYPE);
        tx.put("from", from);
        tx.put("to", to);
        tx.put("amount", amount);
        tx.put("fee", fee);
        tx.put("nonce", nonce);
        tx.put("timestamp", timestamp);
        tx.put("public_key", publicKey);
        checkFields(tx);
        return tx;
    }

    /** Parse an unsigned envelope or a signed transaction from QR / clipboard text. */
    public static JSONObject parse(String text) {
        if (text == null || text.trim().isEmpty()) {
            throw new IllegalArgumentException("empty transaction");
        }
        String clean = text.trim();
        if (clean.length() > MAX_PAYLOAD) {
            throw new IllegalArgumentException("transaction payload is too large");
        }
        if (!clean.startsWith("{")) {
            throw new IllegalArgumentException("expected SaveCoins transaction JSON");
        }
        try {
            JSONObject tx = new JSONObject(clean);
            boolean unsigned = UNSIGNED_TYPE.equals(tx.optString("type"));
            boolean signed = tx.has("signature");
            if (unsigned == signed) {
                throw new IllegalArgumentException(
                        "expected an unsigned request or a signed transaction, not both");
            }
            checkFields(tx);
            return tx;
        } catch (IllegalArgumentException error) {
            throw error;
        } catch (Exception error) {
            throw new IllegalArgumentException("malformed transaction JSON");
        }
    }

    public static boolean isUnsigned(JSONObject tx) {
        return UNSIGNED_TYPE.equals(tx.optString("type")) && !tx.has("signature");
    }

    public static boolean isSigned(JSONObject tx) {
        return !tx.has("type") && tx.has("signature");
    }

    /** Consensus field checks that do not require a node or a private key. */
    public static void checkFields(JSONObject tx) {
        String from = lower(tx.optString("from", ""));
        String to = lower(tx.optString("to", ""));
        String publicKey = lower(tx.optString("public_key", ""));
        if (!SvcWallet.isValidAddress(from) || !SvcWallet.isValidAddress(to)) {
            throw new IllegalArgumentException("invalid sender or recipient address");
        }
        if (!addressFromPublicKey(publicKey).equals(from)) {
            throw new IllegalArgumentException("public key does not match sender address");
        }
        long amount = tx.optLong("amount", -1);
        long fee = tx.optLong("fee", -1);
        long nonce = tx.optLong("nonce", -1);
        long timestamp = tx.optLong("timestamp", -1);
        if (amount <= 0 || amount > SvcPayment.MAX_SUPPLY) {
            throw new IllegalArgumentException("amount outside the allowed supply range");
        }
        if (fee < 0 || nonce < 0 || timestamp <= 0) {
            throw new IllegalArgumentException("invalid fee, nonce or timestamp");
        }
        if (minimumFee(from, publicKey, to, amount, fee, nonce, timestamp) > fee) {
            throw new IllegalArgumentException("fee is below the consensus minimum");
        }
        if (tx.has("signature") && !isLowerHex(tx.optString("signature", ""), SIGNATURE_BYTES * 2)) {
            throw new IllegalArgumentException("invalid ECDSA signature hex");
        }
    }

    /**
     * Sign an unsigned envelope locally. The sender address and public key must
     * belong to the loaded wallet; the node is never contacted.
     */
    public static JSONObject sign(SvcWallet signer, JSONObject unsigned) throws Exception {
        if (!isUnsigned(unsigned)) {
            throw new IllegalArgumentException("not an unsigned transfer request");
        }
        if (!signer.getAddress().equals(lower(unsigned.optString("from", "")))) {
            throw new IllegalArgumentException("this wallet cannot sign for " + shortFrom(unsigned));
        }
        if (!signer.getPublicKey().equals(lower(unsigned.optString("public_key", "")))) {
            throw new IllegalArgumentException("public key does not match this wallet");
        }
        return signer.signTransfer(
                lower(unsigned.optString("to", "")),
                unsigned.getLong("amount"),
                unsigned.getLong("fee"),
                unsigned.getLong("nonce"),
                unsigned.getLong("timestamp"));
    }

    /** Verify the P-521 signature over the canonical payload locally. */
    public static void verifySigned(JSONObject tx) {
        if (!isSigned(tx)) {
            throw new IllegalArgumentException("not a signed transaction");
        }
        checkFields(tx);
        String signature = tx.optString("signature", "").toLowerCase(Locale.ROOT);
        BigInteger r = new BigInteger(signature.substring(0, SIGNATURE_BYTES), 16);
        BigInteger s = new BigInteger(signature.substring(SIGNATURE_BYTES), 16);
        if (r.signum() <= 0 || s.signum() <= 0
                || r.compareTo(DOMAIN.getN()) >= 0 || s.compareTo(DOMAIN.getN()) >= 0) {
            throw new IllegalArgumentException("signature values outside the curve order");
        }
        byte[] prehash = prehash(tx);
        ECDSASigner verifier = new ECDSASigner();
        verifier.init(false, new ECPublicKeyParameters(
                decodePublicKey(tx.optString("public_key")), DOMAIN));
        if (!verifier.verifySignature(prehash, r, s)) {
            throw new IllegalArgumentException("transaction signature does not match");
        }
    }

    /** Address = svc1 + hex(SHA-512(compressed SEC1 public key)), as in Rust core::tx. */
    public static String addressFromPublicKey(String publicKeyHex) {
        return "svc1" + SvcWallet.hex(SvcWallet.sha512(
                decodePublicKey(publicKeyHex).getEncoded(true)));
    }

    private static ECPoint decodePublicKey(String publicKeyHex) {
        String clean = publicKeyHex == null ? "" : publicKeyHex.trim().toLowerCase(Locale.ROOT);
        if (!isLowerHex(clean, PUBLIC_KEY_HEX)) {
            throw new IllegalArgumentException("public key must be 134 hex characters");
        }
        try {
            ECPoint point = DOMAIN.getCurve().decodePoint(hexBytes(clean)).normalize();
            if (!point.isValid()) {
                throw new IllegalArgumentException("public key is not on secp521r1");
            }
            return point;
        } catch (IllegalArgumentException error) {
            throw error;
        } catch (Exception error) {
            throw new IllegalArgumentException("invalid compressed P-521 public key");
        }
    }

    /** Matches Rust core::tx::minimum_fee: canonical payload + fixed signature. */
    public static long minimumFee(String from, String publicKey, String to,
                                  long amount, long fee, long nonce, long timestamp) {
        if (amount <= 0) {
            return 0;
        }
        long quote = 1;
        for (int i = 0; i < 8; i++) {
            String canonical = canonical(from, publicKey, to, amount, quote, nonce, timestamp);
            long required = canonical.getBytes(StandardCharsets.UTF_8).length + SIGNATURE_BYTES;
            if (required == quote) {
                return quote;
            }
            quote = required;
        }
        return quote;
    }

    public static String canonical(JSONObject tx) {
        return canonical(lower(tx.optString("from", "")),
                lower(tx.optString("public_key", "")),
                lower(tx.optString("to", "")),
                tx.optLong("amount"),
                tx.optLong("fee"),
                tx.optLong("nonce"),
                tx.optLong("timestamp"));
    }

    public static String idHex(JSONObject tx) {
        return SvcWallet.hex(SvcWallet.sha512(
                canonical(tx).getBytes(StandardCharsets.UTF_8)));
    }

    private static String canonical(String from, String publicKey, String to,
                                    long amount, long fee, long nonce, long timestamp) {
        return SvcWallet.NETWORK + "|" + from + "|" + to + "|" + amount + "|" + fee
                + "|" + nonce + "|" + timestamp + "|" + publicKey;
    }

    private static byte[] prehash(JSONObject tx) {
        return SvcWallet.sha512(
                ("SVC-SIGN-v2|" + canonical(tx)).getBytes(StandardCharsets.UTF_8));
    }

    private static boolean isLowerHex(String value, int length) {
        return value != null && value.length() == length
                && value.matches("[0-9a-f]+");
    }

    private static byte[] hexBytes(String hex) {
        byte[] bytes = new byte[hex.length() / 2];
        for (int i = 0; i < bytes.length; i++) {
            bytes[i] = (byte) Integer.parseInt(hex.substring(i * 2, i * 2 + 2), 16);
        }
        return bytes;
    }

    private static String lower(String value) {
        return value == null ? "" : value.trim().toLowerCase(Locale.ROOT);
    }

    private static String shortFrom(JSONObject tx) {
        String from = lower(tx.optString("from", ""));
        return from.length() > 22 ? from.substring(0, 22) + "…" : from;
    }
}
