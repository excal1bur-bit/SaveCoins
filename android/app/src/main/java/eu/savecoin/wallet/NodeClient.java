package eu.savecoin.wallet;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.util.Locale;

/**
 * HTTP client for a SaveCoins node. With --public-api the read endpoints and
 * POST /api/tx need no token; the optional token keeps private nodes working.
 */
public final class NodeClient {
    private final String baseUrl;
    private final String token;

    public NodeClient(String baseUrl, String token) {
        String clean = baseUrl == null ? "" : baseUrl.trim();
        while (clean.endsWith("/")) {
            clean = clean.substring(0, clean.length() - 1);
        }
        if (!clean.startsWith("http://") && !clean.startsWith("https://")) {
            String host = clean.split("[/:]")[0].toLowerCase(Locale.ROOT);
            boolean loopback = host.equals("127.0.0.1") || host.equals("localhost")
                    || host.equals("::1") || host.equals("[::1]");
            clean = (loopback ? "http://" : "https://") + clean;
        }
        this.baseUrl = clean;
        this.token = token == null ? "" : token.trim();
    }

    public JSONObject health() throws Exception {
        return (JSONObject) request("GET", "/api/health", null);
    }

    public JSONObject status() throws Exception {
        return (JSONObject) request("GET", "/api/status", null);
    }

    public JSONObject tip() throws Exception {
        return (JSONObject) request("GET", "/api/tip", null);
    }

    public JSONObject header(long index) throws Exception {
        return (JSONObject) request("GET", "/api/header?index=" + Math.max(0, index), null);
    }

    public JSONArray headers(long from, int count) throws Exception {
        return (JSONArray) request("GET",
                "/api/headers?from=" + Math.max(0, from) + "&count=" + Math.max(1, count), null);
    }

    public JSONObject proof(String txid) throws Exception {
        return (JSONObject) request("GET",
                "/api/proof?txid=" + URLEncoder.encode(txid, "UTF-8"), null);
    }

    public JSONObject balance(String address) throws Exception {
        return (JSONObject) request("GET",
                "/api/balance?address=" + URLEncoder.encode(address, "UTF-8"), null);
    }

    public JSONArray activity(String address) throws Exception {
        return (JSONArray) request("GET",
                "/api/activity?address=" + URLEncoder.encode(address, "UTF-8"), null);
    }

    public JSONArray blocks(long from, int count) throws Exception {
        return (JSONArray) request("GET",
                "/api/blocks?from=" + Math.max(0, from) + "&count=" + Math.max(1, count), null);
    }

    public JSONObject fee(JSONObject transaction) throws Exception {
        return (JSONObject) request("POST", "/api/fee", transaction);
    }

    public JSONObject submit(JSONObject transaction) throws Exception {
        return (JSONObject) request("POST", "/api/tx", transaction);
    }

    public JSONObject template(String miner) throws Exception {
        return (JSONObject) request("GET",
                "/api/template?miner=" + URLEncoder.encode(miner, "UTF-8"), null);
    }

    public JSONObject submitBlock(JSONObject block) throws Exception {
        return (JSONObject) request("POST", "/api/block", block);
    }

    private Object request(String method, String path, JSONObject body) throws Exception {
        HttpURLConnection connection = (HttpURLConnection) new URL(baseUrl + path).openConnection();
        connection.setConnectTimeout(15_000);
        connection.setReadTimeout(20_000);
        connection.setRequestMethod(method);
        connection.setRequestProperty("Accept", "application/json");
        connection.setRequestProperty("User-Agent", "SaveCoins-Android/1.0");
        if (!token.isEmpty()) {
            connection.setRequestProperty("Authorization", "Bearer " + token);
        }
        if (body != null) {
            byte[] payload = body.toString().getBytes(StandardCharsets.UTF_8);
            connection.setDoOutput(true);
            connection.setRequestProperty("Content-Type", "application/json");
            connection.setFixedLengthStreamingMode(payload.length);
            try (OutputStream output = connection.getOutputStream()) {
                output.write(payload);
            }
        }

        int status = connection.getResponseCode();
        InputStream stream = status >= 200 && status < 300
                ? connection.getInputStream()
                : connection.getErrorStream();
        String text = readAll(stream);
        connection.disconnect();

        if (status < 200 || status >= 300) {
            String message = text;
            try {
                JSONObject error = new JSONObject(text);
                message = error.optString("error", text);
            } catch (Exception ignored) {
                // Non-JSON proxy error; keep the raw body.
            }
            throw new IOException("node returned HTTP " + status + ": " + message);
        }
        if (text == null || text.trim().isEmpty()) {
            return new JSONObject();
        }
        String trimmed = text.trim();
        return trimmed.startsWith("[") ? new JSONArray(trimmed) : new JSONObject(trimmed);
    }

    private static String readAll(InputStream stream) throws IOException {
        if (stream == null) {
            return "";
        }
        try (InputStream input = stream; ByteArrayOutputStream output = new ByteArrayOutputStream()) {
            byte[] buffer = new byte[8192];
            int read;
            while ((read = input.read(buffer)) != -1) {
                output.write(buffer, 0, read);
            }
            return new String(output.toByteArray(), StandardCharsets.UTF_8);
        }
    }
}
