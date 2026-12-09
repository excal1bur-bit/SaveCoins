package eu.savecoin.wallet;

import org.bouncycastle.asn1.x9.X9ECParameters;
import org.bouncycastle.crypto.ec.CustomNamedCurves;
import org.bouncycastle.crypto.params.ECDomainParameters;
import org.bouncycastle.crypto.params.ECPrivateKeyParameters;
import org.bouncycastle.crypto.signers.ECDSASigner;
import org.bouncycastle.math.ec.ECPoint;
import org.json.JSONException;
import org.json.JSONObject;

import java.math.BigDecimal;
import java.math.BigInteger;
import java.math.RoundingMode;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.util.Locale;

/**
 * A SaveCoins P-521 wallet. The on-disk format matches the Rust CLI:
 * wallet version 3, compressed SEC1 public key, 66-byte private scalar,
 * and "svc1" + SHA-512(compressed public key) addresses.
 */
public final class SvcWallet {
    public static final String NETWORK = "svc-v2";
    public static final int WALLET_VERSION = 3;

    private static final X9ECParameters CURVE = CustomNamedCurves.getByName("secp521r1");
    private static final ECDomainParameters DOMAIN = new ECDomainParameters(
            CURVE.getCurve(), CURVE.getG(), CURVE.getN(), CURVE.getH());
    private static final int SCALAR_BYTES = 66;
    private static final int SIGNATURE_BYTES = 132;

    private final String name;
    private final String address;
    private final String publicKey;
    private final String secret;
    private final long created;

    private SvcWallet(String name, String address, String publicKey, String secret, long created) {
        this.name = name;
        this.address = address;
        this.publicKey = publicKey;
        this.secret = secret;
        this.created = created;
    }

    public static SvcWallet generate(String name) {
        SecureRandom random = new SecureRandom();
        BigInteger n = DOMAIN.getN();
        BigInteger d;
        do {
            d = new BigInteger(521, random);
        } while (d.signum() <= 0 || d.compareTo(n) >= 0);
        return fromScalar(d, name, System.currentTimeMillis() / 1000L);
    }

    public static SvcWallet fromSecret(String secretHex, String name) {
        BigInteger d = parseScalar(secretHex);
        return fromScalar(d, name, System.currentTimeMillis() / 1000L);
    }

    public static SvcWallet fromJson(String json, String fallbackName) throws JSONException {
        JSONObject object = new JSONObject(json);
        String secret = object.getString("secret");
        String name = object.optString("name", fallbackName);
        SvcWallet wallet = fromSecret(secret, name);
        if (object.has("address") && !object.getString("address").equals(wallet.address)) {
            throw new IllegalArgumentException("wallet address does not match its private key");
        }
        if (object.has("public_key") && !object.getString("public_key").equals(wallet.publicKey)) {
            throw new IllegalArgumentException("wallet public key does not match its private key");
        }
        return wallet;
    }

    private static SvcWallet fromScalar(BigInteger d, String name, long created) {
        ECPoint q = DOMAIN.getG().multiply(d).normalize();
        byte[] compressed = q.getEncoded(true);
        String publicKey = hex(compressed);
        String address = "svc1" + hex(sha512(compressed));
        String secret = hex(padded(d, SCALAR_BYTES));
        return new SvcWallet(
                name == null || name.isEmpty() ? "android" : name,
                address,
                publicKey,
                secret,
                created);
    }

    private static BigInteger parseScalar(String secretHex) {
        String clean = secretHex.trim().replace("0x", "").replaceAll("\\s+", "");
        if (clean.isEmpty() || clean.length() > SCALAR_BYTES * 2
                || !clean.matches("[0-9a-fA-F]+")) {
            throw new IllegalArgumentException("private key must be 1-132 hex characters");
        }
        BigInteger d = new BigInteger(clean, 16);
        if (d.signum() <= 0 || d.compareTo(DOMAIN.getN()) >= 0) {
            throw new IllegalArgumentException("private key is outside the P-521 scalar range");
        }
        return d;
    }

    /**
     * Build and sign a transfer exactly like Rust core::tx::Transaction::sign:
     * canonical = NETWORK|from|to|amount|fee|nonce|timestamp|public_key and the
     * signature is ECDSA over SHA-512("SVC-SIGN-v2|" + canonical).
     */
    public JSONObject signTransfer(String to, long amount, long fee, long nonce, long timestamp)
            throws Exception {
        if (!isValidAddress(to)) {
            throw new IllegalArgumentException("recipient is not a valid svc-v2 address");
        }
        if (amount <= 0) {
            throw new IllegalArgumentException("amount must be positive");
        }
        long requiredFee = autoFee(to, amount, nonce, timestamp);
        if (fee < requiredFee) {
            throw new IllegalArgumentException("fee is below the consensus minimum of "
                    + formatUnits(requiredFee) + " SVC");
        }
        String canonical = NETWORK + "|" + address + "|" + to + "|" + amount + "|" + fee
                + "|" + nonce + "|" + timestamp + "|" + publicKey;
        byte[] prehash = sha512(("SVC-SIGN-v2|" + canonical).getBytes(StandardCharsets.UTF_8));

        ECDSASigner signer = new ECDSASigner();
        signer.init(true, new ECPrivateKeyParameters(new BigInteger(secret, 16), DOMAIN));
        BigInteger[] rs = signer.generateSignature(prehash);
        byte[] signature = new byte[SIGNATURE_BYTES];
        System.arraycopy(padded(rs[0], SCALAR_BYTES), 0, signature, 0, SCALAR_BYTES);
        System.arraycopy(padded(rs[1], SCALAR_BYTES), 0, signature, SCALAR_BYTES, SCALAR_BYTES);

        JSONObject tx = new JSONObject();
        tx.put("from", address);
        tx.put("to", to);
        tx.put("amount", amount);
        tx.put("fee", fee);
        tx.put("nonce", nonce);
        tx.put("timestamp", timestamp);
        tx.put("public_key", publicKey);
        tx.put("signature", hex(signature));
        return tx;
    }

    public JSONObject toWalletJson() throws JSONException {
        JSONObject object = new JSONObject();
        object.put("version", WALLET_VERSION);
        object.put("name", name);
        object.put("address", address);
        object.put("public_key", publicKey);
        object.put("created", created);
        object.put("secret", secret);
        return object;
    }

    public String getName() {
        return name;
    }

    public String getAddress() {
        return address;
    }

    public String getPublicKey() {
        return publicKey;
    }

    /** Hex-encoded 66-byte scalar. Treat this as the wallet's spending key. */
    public String getSecret() {
        return secret;
    }

    public long getCreated() {
        return created;
    }

    public static boolean isValidAddress(String address) {
        return address != null && address.matches("^svc1[0-9a-f]{128}$");
    }

    /**
     * Bitcoin-style minimum fee: serialized transaction bytes × rate. Matches
     * Rust core::tx::auto_fee, including the fixed-point adjustment because the
     * fee itself is part of the canonical payload.
     */
    public long autoFee(String to, long amount, long nonce, long timestamp) {
        if (amount <= 0) {
            return 0;
        }
        long fee = 1;
        for (int i = 0; i < 8; i++) {
            long required = Math.max(1, transactionSize(to, amount, fee, nonce, timestamp));
            if (required == fee) {
                return fee;
            }
            fee = required;
        }
        return fee;
    }

    private long transactionSize(String to, long amount, long fee, long nonce, long timestamp) {
        String canonical = NETWORK + "|" + address + "|" + to + "|" + amount + "|" + fee
                + "|" + nonce + "|" + timestamp + "|" + publicKey;
        return canonical.getBytes(StandardCharsets.UTF_8).length + SIGNATURE_BYTES;
    }

    /** Parse a decimal SVC string into 1e-8 base units without floating point. */
    public static long parseUnits(String value) {
        String clean = value.trim();
        if (clean.isEmpty()) {
            throw new IllegalArgumentException("amount is empty");
        }
        BigDecimal decimal;
        try {
            decimal = new BigDecimal(clean);
        } catch (NumberFormatException error) {
            throw new IllegalArgumentException("amount is not a number");
        }
        if (decimal.signum() < 0) {
            throw new IllegalArgumentException("amount cannot be negative");
        }
        try {
            return decimal.movePointRight(8).setScale(0, RoundingMode.DOWN).longValueExact();
        } catch (ArithmeticException error) {
            throw new IllegalArgumentException("amount is too large or has too many decimals");
        }
    }

    public static String formatUnits(long units) {
        return BigDecimal.valueOf(units, 8)
                .stripTrailingZeros()
                .toPlainString();
    }

    public static byte[] sha512(byte[] input) {
        try {
            return MessageDigest.getInstance("SHA-512").digest(input);
        } catch (Exception error) {
            throw new IllegalStateException("SHA-512 is unavailable", error);
        }
    }

    public static String hex(byte[] bytes) {
        StringBuilder builder = new StringBuilder(bytes.length * 2);
        for (byte value : bytes) {
            builder.append(String.format(Locale.ROOT, "%02x", value & 0xff));
        }
        return builder.toString();
    }

    private static byte[] padded(BigInteger value, int size) {
        byte[] raw = value.toByteArray();
        byte[] out = new byte[size];
        if (raw.length > size) {
            System.arraycopy(raw, raw.length - size, out, 0, size);
        } else {
            System.arraycopy(raw, 0, out, size - raw.length, raw.length);
        }
        return out;
    }
}
