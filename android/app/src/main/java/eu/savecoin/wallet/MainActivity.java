package eu.savecoin.wallet;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.graphics.Typeface;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.text.InputType;
import android.view.View;
import android.widget.Button;
import android.widget.EditText;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;

import org.json.JSONArray;
import org.json.JSONObject;

import java.text.SimpleDateFormat;
import java.util.Date;
import java.util.Locale;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Single-screen mobile wallet: node/chain information, local P-521 key,
 * balance, locally signed transfers and recent activity.
 */
public final class MainActivity extends Activity {
    private final ExecutorService executor = Executors.newSingleThreadExecutor();
    private final Handler main = new Handler(Looper.getMainLooper());
    private final AtomicBoolean busy = new AtomicBoolean(false);

    private WalletStore store;
    private SvcWallet wallet;
    private String nodeUrl = "https://node.savecoin.eu";
    private String nodeToken = "";
    private long balanceUnits = 0;
    private long nextNonce = 0;
    private boolean balanceLoaded = false;

    private TextView statusText;
    private EditText nodeUrlView;
    private EditText nodeTokenView;
    private TextView chainText;
    private TextView walletName;
    private TextView walletAddress;
    private TextView walletBalance;
    private TextView walletNonce;
    private TextView activityText;
    private TextView logText;
    private Button refreshButton;
    private Button sendButton;
    private Button copyButton;
    private Button exportButton;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.activity_main);
        store = new WalletStore(this);
        bindViews();

        nodeUrl = store.getNodeUrl();
        nodeToken = store.getNodeToken();
        nodeUrlView.setText(nodeUrl);
        nodeTokenView.setText(nodeToken);

        try {
            wallet = store.load();
        } catch (Exception error) {
            log("wallet could not be opened: " + error.getMessage());
            toast("Wallet key unavailable — import your backup");
        }

        updateWalletUi();
        refreshAll();
    }

    private void bindViews() {
        statusText = findViewById(R.id.statusText);
        nodeUrlView = findViewById(R.id.nodeUrl);
        nodeTokenView = findViewById(R.id.nodeToken);
        chainText = findViewById(R.id.chainText);
        walletName = findViewById(R.id.walletName);
        walletAddress = findViewById(R.id.walletAddress);
        walletBalance = findViewById(R.id.walletBalance);
        walletNonce = findViewById(R.id.walletNonce);
        activityText = findViewById(R.id.activityText);
        logText = findViewById(R.id.logText);
        refreshButton = findViewById(R.id.refresh);
        sendButton = findViewById(R.id.send);
        copyButton = findViewById(R.id.copyAddress);
        exportButton = findViewById(R.id.exportWallet);

        findViewById(R.id.saveSettings).setOnClickListener(view -> {
            applySettings(true);
            refreshAll();
        });
        refreshButton.setOnClickListener(view -> {
            applySettings(false);
            refreshAll();
        });
        findViewById(R.id.createWallet).setOnClickListener(view -> confirmCreate());
        findViewById(R.id.importWallet).setOnClickListener(view -> showImportDialog());
        copyButton.setOnClickListener(view -> copyAddress());
        exportButton.setOnClickListener(view -> showExportDialog());
        sendButton.setOnClickListener(view -> confirmSend());
    }

    private void applySettings(boolean announce) {
        String url = nodeUrlView.getText().toString().trim();
        if (url.isEmpty()) {
            url = "https://node.savecoin.eu";
            nodeUrlView.setText(url);
        }
        nodeUrl = url;
        nodeToken = nodeTokenView.getText().toString().trim();
        store.setNodeUrl(nodeUrl);
        store.setNodeToken(nodeToken);
        if (announce) {
            toast("Node settings saved");
        }
    }

    private void updateWalletUi() {
        if (wallet == null) {
            walletName.setText("No wallet yet");
            walletAddress.setText("Create or import a wallet to receive SVC.");
            walletBalance.setText("—");
            walletNonce.setText("nonce: —");
            copyButton.setEnabled(false);
            exportButton.setEnabled(false);
            sendButton.setEnabled(false);
            return;
        }
        walletName.setText(wallet.getName() + " · P-521");
        walletAddress.setText(wallet.getAddress());
        walletNonce.setText(balanceLoaded ? "nonce: " + nextNonce : "nonce: —");
        walletBalance.setText(balanceLoaded ? SvcWallet.formatUnits(balanceUnits) + " SVC" : "—");
        copyButton.setEnabled(true);
        exportButton.setEnabled(true);
        sendButton.setEnabled(true);
    }

    private void refreshAll() {
        if (!busy.compareAndSet(false, true)) {
            return;
        }
        applySettings(false);
        final String url = nodeUrl;
        final String token = nodeToken;
        final SvcWallet current = wallet;

        statusText.setText("Connecting to " + url + " …");
        refreshButton.setEnabled(false);

        executor.execute(() -> {
            try {
                NodeClient client = new NodeClient(url, token);
                JSONObject health = client.health();
                JSONObject status = client.status();
                long height = status.optLong("height", health.optLong("height", 0));
                JSONObject balance = current == null ? null : client.balance(current.getAddress());
                JSONArray activity = current == null ? null : client.activity(current.getAddress());
                JSONArray blocks = client.blocks(Math.max(0, height - 4), 5);

                main.post(() -> {
                    if (wallet != current) {
                        finishBusy();
                        return;
                    }
                    applyStatus(status, blocks);
                    if (balance != null) {
                        applyBalance(balance);
                    }
                    renderActivity(activity, current);
                    statusText.setText("Connected to " + status.optString("network", "node")
                            + " at height " + status.optLong("height") + ".");
                    finishBusy();
                });
            } catch (Exception error) {
                main.post(() -> {
                    statusText.setText("Connection failed: " + error.getMessage());
                    chainText.setText("No chain data. Check the node URL and that it serves HTTPS.");
                    log("refresh: " + error.getMessage());
                    finishBusy();
                });
            }
        });
    }

    private void finishBusy() {
        busy.set(false);
        refreshButton.setEnabled(true);
    }

    private void applyStatus(JSONObject status, JSONArray blocks) {
        StringBuilder text = new StringBuilder();
        long height = status.optLong("height");
        text.append("network ").append(status.optString("network", "?"))
                .append(" · protocol ").append(status.optInt("protocol"))
                .append("\nheight ").append(height)
                .append(" · bits ").append(status.optInt("bits"))
                .append(" · difficulty ").append(status.optDouble("difficulty"))
                .append(" · mempool ").append(status.optLong("mempool"))
                .append(" · peers ").append(status.optLong("peers"))
                .append("\ntip ").append(status.optString("tip", "—"));
        text.append("\nminer ").append(status.optString("miner", "—"));

        if (blocks != null && blocks.length() > 0) {
            text.append("\n\nrecent blocks");
            for (int i = blocks.length() - 1; i >= 0; i--) {
                JSONObject block = blocks.optJSONObject(i);
                if (block == null) {
                    continue;
                }
                text.append("\n  #").append(block.optLong("index"))
                        .append("  ").append(block.optInt("txs")).append(" tx")
                        .append("  ").append(formatTime(block.optLong("timestamp")));
            }
        }
        chainText.setText(text.toString());
    }

    private void applyBalance(JSONObject balance) {
        balanceUnits = balance.optLong("balance");
        nextNonce = balance.optLong("pending_nonce", balance.optLong("nonce"));
        balanceLoaded = true;
        walletBalance.setText(SvcWallet.formatUnits(balanceUnits) + " SVC");
        walletNonce.setText("nonce: " + nextNonce);
    }

    private void renderActivity(JSONArray activity, SvcWallet current) {
        if (current == null) {
            activityText.setText("No wallet loaded.");
            return;
        }
        if (activity == null || activity.length() == 0) {
            activityText.setText("No transactions yet.");
            return;
        }
        StringBuilder text = new StringBuilder();
        int shown = 0;
        for (int i = 0; i < activity.length() && shown < 8; i++) {
            JSONObject tx = activity.optJSONObject(i);
            if (tx == null) {
                continue;
            }
            boolean incoming = current.getAddress().equals(tx.optString("to"));
            String sign = incoming ? "+" : "−";
            String other = incoming ? tx.optString("from") : tx.optString("to");
            String where = tx.optBoolean("pending") ? "pending" : "block " + tx.optLong("block");
            text.append(sign).append(SvcWallet.formatUnits(tx.optLong("amount"))).append(" SVC  ")
                    .append(where).append("  ").append(formatTime(tx.optLong("timestamp")))
                    .append("\n  ").append(shortAddress(other)).append("\n");
            shown++;
        }
        activityText.setText(text.toString());
    }

    private void confirmCreate() {
        if (wallet == null) {
            createWallet();
            return;
        }
        new AlertDialog.Builder(this)
                .setTitle("Replace current wallet?")
                .setMessage("The current private key will be removed from this device. "
                        + "Export it first if it holds funds.")
                .setPositiveButton("Replace", (dialog, which) -> createWallet())
                .setNegativeButton("Cancel", null)
                .show();
    }

    private void createWallet() {
        statusText.setText("Creating a P-521 key on this device …");
        executor.execute(() -> {
            try {
                SvcWallet generated = SvcWallet.generate("android");
                store.save(generated);
                main.post(() -> {
                    wallet = generated;
                    balanceLoaded = false;
                    balanceUnits = 0;
                    nextNonce = 0;
                    updateWalletUi();
                    statusText.setText("Wallet created.");
                    log("new wallet " + generated.getAddress());
                    showBackupWarning();
                    refreshAll();
                });
            } catch (Exception error) {
                main.post(() -> {
                    statusText.setText("Wallet creation failed.");
                    log("create: " + error.getMessage());
                });
            }
        });
    }

    private void showImportDialog() {
        EditText input = new EditText(this);
        input.setHint("132-hex private key or wallet v3 JSON");
        input.setInputType(InputType.TYPE_CLASS_TEXT
                | InputType.TYPE_TEXT_FLAG_MULTI_LINE
                | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        input.setMinLines(4);
        input.setMaxLines(12);

        new AlertDialog.Builder(this)
                .setTitle("Import wallet")
                .setMessage("Paste the P-521 private scalar as hex, or a wallet v3 JSON backup. "
                        + "The key is encrypted with the Android Keystore after import.")
                .setView(input)
                .setPositiveButton("Import", (dialog, which) -> importWallet(input.getText().toString()))
                .setNegativeButton("Cancel", null)
                .show();
    }

    private void importWallet(String text) {
        final String trimmed = text.trim();
        if (trimmed.isEmpty()) {
            toast("Nothing to import");
            return;
        }
        executor.execute(() -> {
            try {
                SvcWallet imported = trimmed.startsWith("{")
                        ? SvcWallet.fromJson(trimmed, "android")
                        : SvcWallet.fromSecret(trimmed, "android");
                store.save(imported);
                main.post(() -> {
                    wallet = imported;
                    balanceLoaded = false;
                    balanceUnits = 0;
                    nextNonce = 0;
                    updateWalletUi();
                    statusText.setText("Wallet imported.");
                    log("imported wallet " + imported.getAddress());
                    refreshAll();
                });
            } catch (Exception error) {
                main.post(() -> log("import: " + error.getMessage()));
            }
        });
    }

    private void copyAddress() {
        if (wallet == null) {
            toast("No wallet yet");
            return;
        }
        copyText("SaveCoins address", wallet.getAddress());
        toast("Address copied");
    }

    private void copyText(String label, String value) {
        ClipboardManager clipboard = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
        clipboard.setPrimaryClip(ClipData.newPlainText(label, value));
    }

    private void showExportDialog() {
        if (wallet == null) {
            toast("No wallet yet");
            return;
        }
        try {
            final String json = wallet.toWalletJson().toString(2);
            TextView body = new TextView(this);
            body.setText(json);
            body.setTextIsSelectable(true);
            body.setTypeface(Typeface.MONOSPACE);
            body.setTextSize(11);
            body.setPadding(28, 20, 28, 20);
            ScrollView scroll = new ScrollView(this);
            scroll.addView(body);

            new AlertDialog.Builder(this)
                    .setTitle("Wallet backup")
                    .setMessage("Anyone with this text can spend your SVC. Store it offline. "
                            + "The Rust CLI accepts it as data/wallet/<name>.json.")
                    .setView(scroll)
                    .setPositiveButton("Copy", (dialog, which) -> {
                        copyText("SaveCoins wallet", json);
                        toast("Wallet JSON copied");
                    })
                    .setNegativeButton("Close", null)
                    .show();
        } catch (Exception error) {
            log("export: " + error.getMessage());
        }
    }

    private void showBackupWarning() {
        new AlertDialog.Builder(this)
                .setTitle("Back up your wallet")
                .setMessage("The key is sealed with the Android Keystore on this device. "
                        + "If you uninstall the app or wipe the device, the key and its funds are lost "
                        + "unless you exported the wallet first.\n\nUse Export and store the JSON offline.")
                .setPositiveButton("OK", null)
                .show();
    }

    private void confirmSend() {
        if (wallet == null) {
            toast("Create or import a wallet first");
            return;
        }
        if (!balanceLoaded) {
            toast("Balance is not loaded yet");
            return;
        }
        String to = ((EditText) findViewById(R.id.toAddress)).getText().toString().trim().toLowerCase(Locale.ROOT);
        if (!SvcWallet.isValidAddress(to)) {
            toast("Recipient must be svc1 followed by 128 lowercase hex characters");
            return;
        }

        final long amount;
        try {
            amount = SvcWallet.parseUnits(((EditText) findViewById(R.id.amount)).getText().toString());
        } catch (IllegalArgumentException error) {
            toast(error.getMessage());
            return;
        }
        if (amount <= 0) {
            toast("Amount must be greater than zero");
            return;
        }

        applySettings(false);
        final String url = nodeUrl;
        final String token = nodeToken;
        final String recipient = to;
        final long nonce = nextNonce;
        final long timestamp = System.currentTimeMillis() / 1000L;

        JSONObject template = new JSONObject();
        try {
            template.put("from", wallet.getAddress());
            template.put("to", recipient);
            template.put("amount", amount);
            template.put("fee", 0);
            template.put("nonce", nonce);
            template.put("timestamp", timestamp);
            template.put("public_key", wallet.getPublicKey());
            template.put("signature", "");
        } catch (Exception error) {
            toast("Could not prepare transfer: " + error.getMessage());
            return;
        }

        statusText.setText("Calculating the automatic fee …");
        executor.execute(() -> {
            try {
                NodeClient client = new NodeClient(url, token);
                JSONObject quote = client.fee(template);
                long fee = quote.getLong("fee");
                main.post(() -> showSendConfirmation(recipient, amount, fee, nonce, timestamp));
            } catch (Exception error) {
                main.post(() -> {
                    statusText.setText("Fee calculation failed: " + error.getMessage());
                    log("fee: " + error.getMessage());
                });
            }
        });
    }

    private void showSendConfirmation(String recipient, long amount, long fee,
                                      long nonce, long timestamp) {
        long total = amount + fee;
        if (total < amount) {
            toast("Amount is too large");
            return;
        }
        if (total > balanceUnits) {
            toast("Insufficient balance: need " + SvcWallet.formatUnits(total)
                    + " SVC including the fee");
            return;
        }

        new AlertDialog.Builder(this)
                .setTitle("Confirm transfer")
                .setMessage("Send " + SvcWallet.formatUnits(amount) + " SVC\n"
                        + "To " + shortAddress(recipient) + "\n"
                        + "Automatic fee " + SvcWallet.formatUnits(fee) + " SVC\n"
                        + "Nonce " + nonce + "\n"
                        + "Total " + SvcWallet.formatUnits(total) + " SVC")
                .setPositiveButton("Sign & send",
                        (dialog, which) -> broadcast(recipient, amount, fee, nonce, timestamp))
                .setNegativeButton("Cancel", null)
                .show();
    }

    private void broadcast(String to, long amount, long fee, long nonce, long timestamp) {
        applySettings(false);
        final String url = nodeUrl;
        final String token = nodeToken;
        final SvcWallet signer = wallet;
        statusText.setText("Signing transaction …");

        executor.execute(() -> {
            try {
                JSONObject tx = signer.signTransfer(to, amount, fee, nonce, timestamp);
                NodeClient client = new NodeClient(url, token);
                JSONObject result = client.submit(tx);
                main.post(() -> {
                    String id = result.optString("id", "accepted");
                    statusText.setText("Transaction submitted.");
                    log("broadcast " + id + " · " + SvcWallet.formatUnits(amount) + " SVC");
                    toast("Transaction submitted");
                    refreshAll();
                });
            } catch (Exception error) {
                main.post(() -> {
                    statusText.setText("Transaction failed: " + error.getMessage());
                    log("send: " + error.getMessage());
                    refreshAll();
                });
            }
        });
    }

    private String shortAddress(String address) {
        if (address == null) {
            return "—";
        }
        if (address.length() <= 26) {
            return address;
        }
        return address.substring(0, 14) + "…" + address.substring(address.length() - 8);
    }

    private String formatTime(long seconds) {
        if (seconds <= 0) {
            return "—";
        }
        return new SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.US)
                .format(new Date(seconds * 1000L));
    }

    private void log(String line) {
        String stamp = new SimpleDateFormat("HH:mm:ss", Locale.US).format(new Date());
        String current = logText.getText().toString();
        String next = stamp + "  " + line + "\n" + current;
        if (next.length() > 6000) {
            next = next.substring(0, 6000);
        }
        logText.setText(next);
    }

    private void toast(String message) {
        Toast.makeText(this, message, Toast.LENGTH_SHORT).show();
    }

    @Override
    protected void onDestroy() {
        executor.shutdownNow();
        super.onDestroy();
    }
}
