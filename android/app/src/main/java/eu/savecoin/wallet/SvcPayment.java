package eu.savecoin.wallet;

import org.json.JSONObject;

import java.io.UnsupportedEncodingException;
import java.net.URLDecoder;
import java.net.URLEncoder;
import java.util.Locale;

/**
 * Payment requests and confirmation policy, matching `src/core/payment.rs`.
 * Amounts are base units (1 SVC = 100,000,000 units).
 */
public final class SvcPayment {
    public static final long COIN = 100_000_000L;
    public static final long SMALL_PAYMENT_UNITS = 100L * COIN;
    public static final long MEDIUM_PAYMENT_UNITS = 1_000L * COIN;
    public static final long MAX_SUPPLY = 42_000_000L * COIN;

    public final String address;
    public final Long amount;
    public final String label;
    public final String note;

    private SvcPayment(String address, Long amount, String label, String note) {
        this.address = address;
        this.amount = amount;
        this.label = label;
        this.note = note;
    }

    public static int requiredConfirmations(long amountUnits) {
        if (amountUnits <= SMALL_PAYMENT_UNITS) {
            return 1;
        }
        if (amountUnits <= MEDIUM_PAYMENT_UNITS) {
            return 3;
        }
        return 6;
    }

    public static boolean isSettled(long amountUnits, long confirmations, boolean spvVerified) {
        return spvVerified && confirmations >= requiredConfirmations(amountUnits);
    }

    public String toUri() {
        StringBuilder uri = new StringBuilder("svc:").append(address);
        if (amount != null) {
            uri.append("?amount=").append(amount);
        }
        if (label != null) {
            uri.append(amount == null ? "?" : "&").append("label=").append(encode(label));
        }
        if (note != null) {
            uri.append(amount == null && label == null ? "?" : "&")
                    .append("note=").append(encode(note));
        }
        return uri.toString();
    }

    /** Parse a plain address, `svc:` URI, or JSON payment request. */
    public static SvcPayment parse(String contents) {
        if (contents == null) {
            throw new IllegalArgumentException("empty payment request");
        }
        String value = contents.trim();
        if (value.isEmpty()) {
            throw new IllegalArgumentException("empty payment request");
        }
        if (value.startsWith("{")) {
            try {
                JSONObject json = new JSONObject(value);
                String address = json.optString("address", "").toLowerCase(Locale.ROOT);
                if (!SvcWallet.isValidAddress(address)) {
                    throw new IllegalArgumentException("invalid SaveCoins address");
                }
                Long amount = json.has("amount") && !json.isNull("amount")
                        ? json.getLong("amount") : null;
                return new SvcPayment(
                        address,
                        validateAmount(amount),
                        validateText(json.optString("label", null)),
                        validateText(json.optString("note", null)));
            } catch (IllegalArgumentException error) {
                throw error;
            } catch (Exception error) {
                throw new IllegalArgumentException("malformed JSON payment request");
            }
        }
        String body = value.startsWith("svc://") ? value.substring(6)
                : value.startsWith("svc:") ? value.substring(4) : value;
        int query = body.indexOf('?');
        String addressPart = (query >= 0 ? body.substring(0, query) : body).trim();
        if (addressPart.startsWith("//")) {
            addressPart = addressPart.substring(2);
        }
        String address = addressPart.toLowerCase(Locale.ROOT);
        if (!SvcWallet.isValidAddress(address)) {
            throw new IllegalArgumentException("invalid SaveCoins address");
        }
        Long amount = null;
        String label = null;
        String note = null;
        if (query >= 0) {
            for (String pair : body.substring(query + 1).split("&")) {
                int eq = pair.indexOf('=');
                if (eq <= 0) {
                    throw new IllegalArgumentException("malformed query parameter");
                }
                String key = pair.substring(0, eq).toLowerCase(Locale.ROOT);
                String raw = pair.substring(eq + 1);
                String decoded = decode(raw);
                switch (key) {
                    case "amount":
                        try {
                            amount = validateAmount(Long.parseLong(decoded));
                        } catch (NumberFormatException error) {
                            throw new IllegalArgumentException("invalid amount");
                        }
                        break;
                    case "label":
                        label = validateText(decoded);
                        break;
                    case "note":
                        note = validateText(decoded);
                        break;
                    default:
                        throw new IllegalArgumentException("unknown payment parameter: " + key);
                }
            }
        }
        return new SvcPayment(address, amount, label, note);
    }

    private static Long validateAmount(Long amount) {
        if (amount != null && (amount <= 0 || amount > MAX_SUPPLY)) {
            throw new IllegalArgumentException("amount outside the allowed supply range");
        }
        return amount;
    }

    private static String validateText(String text) {
        if (text == null || text.isEmpty()) {
            return null;
        }
        if (text.length() > 128) {
            throw new IllegalArgumentException("label or note is too long");
        }
        for (int i = 0; i < text.length(); i++) {
            if (Character.isISOControl(text.charAt(i))) {
                throw new IllegalArgumentException("label or note contains control characters");
            }
        }
        return text;
    }

    private static String encode(String value) {
        try {
            return URLEncoder.encode(value, "UTF-8").replace("+", "%20");
        } catch (UnsupportedEncodingException error) {
            throw new IllegalStateException(error);
        }
    }

    private static String decode(String value) {
        try {
            return URLDecoder.decode(value.replace("+", " "), "UTF-8");
        } catch (Exception error) {
            throw new IllegalArgumentException("malformed percent encoding");
        }
    }
}
