package eu.savecoin.wallet;

import androidx.fragment.app.FragmentActivity;
import android.app.AlertDialog;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.Color;
import android.graphics.Typeface;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.text.InputType;
import android.view.View;
import android.view.ViewGroup;
import android.widget.Button;
import android.widget.EditText;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;

import android.Manifest;
import android.content.pm.PackageManager;

import com.google.zxing.BarcodeFormat;
import com.google.zxing.EncodeHintType;
import com.google.zxing.WriterException;
import com.google.zxing.common.BitMatrix;
import com.google.zxing.qrcode.QRCodeWriter;
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel;
import com.journeyapps.barcodescanner.ScanIntentResult;
import com.journeyapps.barcodescanner.ScanOptions;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.File;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.text.SimpleDateFormat;
import java.util.ArrayList;
import java.util.Date;
import java.util.EnumMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.function.Consumer;

/**
 * Single-screen mobile wallet: node/chain information, local P-521 key,
 * balance, locally signed transfers and recent activity.
 */
public final class MainActivity extends FragmentActivity {
    private final ExecutorService executor = Executors.newSingleThreadExecutor();
    private final Handler main = new Handler(Looper.getMainLooper());
    private final AtomicBoolean busy = new AtomicBoolean(false);
    private final AtomicBoolean mining = new AtomicBoolean(false);
    private volatile Thread miningThread;

    private WalletStore store;
    private SvcWallet wallet;
    private SvcSpv spv;
    private String nodeUrl = SvcNodeService.LOCAL_RPC;
    private String nodeToken = "";
    private long balanceUnits = 0;
    private long nextNonce = 0;
    private static final long LOCK_AFTER_MS = 5 * 60_000L;
    private long backgroundedAtMs = 0L;
    private final Runnable autoLockRunnable = this::lockWallet;
    private boolean balanceLoaded = false;
    private String watchAddress = "";
    private String watchPublicKey = "";
    private List<WalletStore.Contact> contacts = new ArrayList<>();
    private Consumer<String> scanHandler;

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
    private TextView miningText;
    private EditText miningAddressView;
    private Button refreshButton;
    private Button sendButton;
    private Button copyButton;
    private Button exportButton;
    private Button startMiningButton;
    private Button stopMiningButton;
    private Button forgetKeyButton;
    private Button createUnsignedButton;
    private TextView contactEmpty;
    private LinearLayout contactListContainer;

    private static final long AUTO_REFRESH_MS = 10000L;
    private final Runnable autoRefresh = new Runnable() {
        @Override
        public void run() {
            if (!isFinishing() && !isDestroyed()) {
                syncMiningUi();
                refreshAll();
                main.postDelayed(this, AUTO_REFRESH_MS);
            }
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.activity_main);
        store = new WalletStore(this);
        bindViews();

        // 0.6.x persisted the public node URL; migrate that stale default to
        // the embedded loopback node before any client is built.
        store.migrateLegacyNodeUrlToEmbedded();
        nodeUrl = store.getNodeUrl();
        try {
            // Create/read the token BEFORE starting the service so the first
            // poll already authenticates (the service reuses the same file).
            nodeToken = SvcNodeService.getOrCreateRpcToken(this);
            store.setNodeToken(nodeToken);
        } catch (Exception error) {
            nodeToken = store.getNodeToken();
            log("local RPC token: " + error.getMessage());
        }
        nodeUrlView.setText(nodeUrl);
        nodeTokenView.setText(nodeToken);
        SvcNodeService.start(this);
        installMiningListener();
        maybeRequestBackgroundConsent();

        watchAddress = store.getWatchAddress();
        watchPublicKey = store.getWatchPublicKey();
        contacts = store.getContacts();
        store.migrateLegacyNodeUrlToEmbedded();
        bootstrapWalletAccess();

        updateWalletUi();
        renderContacts();
        refreshAll();
        main.postDelayed(autoRefresh, AUTO_REFRESH_MS);
    }

    /**
     * Decide the launch gate: migrate a pre-0.7.2 wallet, unlock an encrypted
     * wallet (biometric or password), or create the first password-protected
     * wallet with a custom name.
     */
    private void bootstrapWalletAccess() {
        try {
            if (store.needsLegacyMigration()) {
                promptLegacyMigration();
            } else if (store.isV2Encrypted()) {
                promptUnlock();
            } else if (!store.hasWallet()) {
                showCreateWalletDialog();
            } else {
                // Defensive: a wallet in an unknown format.
                promptLegacyMigration();
            }
        } catch (Exception error) {
            log("wallet bootstrap: " + error.getMessage());
        }
    }

    private void onWalletUnlocked(SvcWallet unlocked) {
        wallet = unlocked;
        watchAddress = "";
        watchPublicKey = "";
        balanceLoaded = false;
        balanceUnits = 0;
        nextNonce = 0;
        updateWalletUi();
        refreshAll();
        armAutoLock();
    }

    /** Lock the signing wallet while leaving the embedded node/service running. */
    private void lockWallet() {
        if (wallet == null) {
            return;
        }
        wallet = null;
        balanceLoaded = false;
        balanceUnits = 0;
        main.removeCallbacks(autoLockRunnable);
        updateWalletUi();
        toast("Wallet locked");
        promptUnlock();
    }

    private void armAutoLock() {
        main.removeCallbacks(autoLockRunnable);
        main.postDelayed(autoLockRunnable, LOCK_AFTER_MS);
    }

    @Override
    public boolean dispatchTouchEvent(android.view.MotionEvent event) {
        // Any interaction while unlocked restarts the 5-minute idle lock timer.
        if (wallet != null) {
            armAutoLock();
        }
        return super.dispatchTouchEvent(event);
    }

    @Override
    protected void onStart() {
        super.onStart();
        if (wallet != null) {
            if (backgroundedAtMs > 0
                    && System.currentTimeMillis() - backgroundedAtMs >= LOCK_AFTER_MS) {
                lockWallet();
            } else {
                armAutoLock();
            }
        }
    }

    @Override
    protected void onStop() {
        super.onStop();
        backgroundedAtMs = System.currentTimeMillis();
        main.removeCallbacks(autoLockRunnable);
    }

    @Override
    protected void onDestroy() {
        main.removeCallbacks(autoRefresh);
        main.removeCallbacks(autoLockRunnable);
        // Do NOT stop MiningEngine here: the foreground node service keeps the
        // process alive and background mining continues after the UI closes.
        MiningEngine.get().setListener(null);
        executor.shutdownNow();
        super.onDestroy();
    }

    private void bindViews() {
        statusText = findViewById(R.id.statusText);
        nodeUrlView = findViewById(R.id.nodeUrl);
        nodeTokenView = findViewById(R.id.nodeToken);
        chainText = findViewById(R.id.chainText);
        walletName = findViewById(R.id.walletName);
        walletAddress = findViewById(R.id.walletAddress);
        walletBalance = findViewById(R.id.walletBalance);
        walletBalance.setOnClickListener(v -> {
            if (wallet == null && store.isV2Encrypted()) {
                promptUnlock();
                return;
            }
            String amount = balanceLoaded
                    ? SvcWallet.formatUnits(balanceUnits) + " SVC"
                    : walletBalance.getText().toString();
            copyText("SVC balance", amount);
            toast("Balance copied");
        });
        walletNonce = findViewById(R.id.walletNonce);
        activityText = findViewById(R.id.activityText);
        logText = findViewById(R.id.logText);
        miningText = findViewById(R.id.miningText);
        miningAddressView = findViewById(R.id.miningAddress);
        refreshButton = findViewById(R.id.refresh);
        sendButton = findViewById(R.id.send);
        copyButton = findViewById(R.id.copyAddress);
        exportButton = findViewById(R.id.exportWallet);
        startMiningButton = findViewById(R.id.startMining);
        stopMiningButton = findViewById(R.id.stopMining);
        forgetKeyButton = findViewById(R.id.forgetKey);
        createUnsignedButton = findViewById(R.id.createUnsigned);
        contactEmpty = findViewById(R.id.contactEmpty);
        contactListContainer = findViewById(R.id.contactListContainer);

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
        forgetKeyButton.setOnClickListener(view -> confirmForgetKey());
        sendButton.setOnClickListener(view -> confirmSend());
        findViewById(R.id.requestQr).setOnClickListener(view -> showPaymentRequestQr());
        findViewById(R.id.showQr).setOnClickListener(view -> showAddressQr());
        findViewById(R.id.scanAddress).setOnClickListener(view -> scanAddress());
        findViewById(R.id.saveContact).setOnClickListener(view -> saveContact());
        createUnsignedButton.setOnClickListener(view -> createUnsigned());
        findViewById(R.id.signOffline).setOnClickListener(view ->
                chooseScanOrPaste("Sign unsigned transfer", this::handleUnsignedInput));
        findViewById(R.id.broadcastSigned).setOnClickListener(view ->
                chooseScanOrPaste("Broadcast signed transfer", this::handleSignedInput));
        startMiningButton.setOnClickListener(view -> startMining());
        stopMiningButton.setOnClickListener(view -> stopMining());
    }

    private void applySettings(boolean announce) {
        String url = nodeUrlView.getText().toString().trim();
        if (url.isEmpty()) {
            url = SvcNodeService.LOCAL_RPC;
            nodeUrlView.setText(url);
        }
        boolean nodeChanged = !url.equals(nodeUrl);
        nodeUrl = url;
        if (nodeChanged) {
            // SPV header history belongs to the previously selected node's chain.
            synchronized (this) {
                spv = null;
            }
        }
        nodeToken = nodeTokenView.getText().toString().trim();
        store.setNodeUrl(nodeUrl);
        store.setNodeToken(nodeToken);
        if (announce) {
            toast("Node settings saved");
        }
    }

    private String activeAddress() {
        String address = wallet != null ? wallet.getAddress() : watchAddress;
        return address == null || address.isEmpty() ? null : address;
    }

    private String activePublicKey() {
        return wallet != null ? wallet.getPublicKey() : watchPublicKey;
    }

    private void updateWalletUi() {
        String address = activeAddress();
        forgetKeyButton.setEnabled(wallet != null);
        createUnsignedButton.setEnabled(address != null && !activePublicKey().isEmpty());
        walletNonce.setText(balanceLoaded ? "nonce: " + nextNonce : "nonce: —");
        walletBalance.setText(balanceLoaded ? SvcWallet.formatUnits(balanceUnits) + " SVC" : "—");
        if (wallet == null) {
            if (address == null) {
                walletName.setText("No wallet yet");
                walletAddress.setText("Create or import a wallet to receive SVC.");
                copyButton.setEnabled(false);
                startMiningButton.setEnabled(false);
            } else {
                walletName.setText("Watch-only (no signing key)");
                walletAddress.setText(address);
                copyButton.setEnabled(true);
                startMiningButton.setEnabled(!MiningEngine.get().isMining());
            }
            exportButton.setEnabled(false);
            sendButton.setEnabled(false);
            return;
        }
        walletName.setText(wallet.getName() + " · P-521");
        walletAddress.setText(wallet.getAddress());
        copyButton.setEnabled(true);
        exportButton.setEnabled(true);
        sendButton.setEnabled(true);
        startMiningButton.setEnabled(!mining.get());
    }

    private void refreshAll() {
        if (!busy.compareAndSet(false, true)) {
            return;
        }
        applySettings(false);
        final String url = nodeUrl;
        final String token = nodeToken;
        final SvcWallet current = wallet;
        final String currentWatch = watchAddress;
        final String account = activeAddress();

        statusText.setText("Sync in progress…");
        refreshButton.setEnabled(false);

        executor.execute(() -> {
            try {
                NodeClient client = new NodeClient(url, token);
                JSONObject health = client.health();
                JSONObject status = client.status();
                long height = status.optLong("height", health.optLong("height", 0));
                JSONObject balance = account == null ? null : client.balance(account);
                JSONArray activity = account == null ? null : client.activity(account);
                JSONArray blocks = client.blocks(Math.max(0, height - 4), 5);

                // Verify the header chain locally and check each confirmed payment's
                // Merkle proof against a validated proof-of-work header.
                SvcSpv light;
                synchronized (this) {
                    if (spv == null) {
                        spv = new SvcSpv(client.header(0));
                    }
                    light = spv;
                }
                light.sync(client, Math.min(height, light.height() + 4000), 5);
                if (activity != null) {
                    for (int i = 0; i < activity.length() && i < 40; i++) {
                        JSONObject tx = activity.optJSONObject(i);
                        if (tx == null) {
                            continue;
                        }
                        if (tx.optBoolean("pending")) {
                            tx.put("spv", "unconfirmed");
                            continue;
                        }
                        try {
                            JSONObject header = light.verifyPayment(
                                    client.proof(tx.optString("id")));
                            tx.put("spv", "verified");
                            tx.put("confirmations", SvcSpv.confirmations(
                                    light.height(), header.optLong("index")));
                        } catch (Exception error) {
                            tx.put("spv", "failed");
                            log("spv proof: " + error.getMessage());
                        }
                    }
                }
                final String spvSummary = "SPV " + (light.height() >= height ? "verified" : "syncing")
                        + " · header " + light.height() + " · " + light.tipHash().substring(0, 16)
                        + "…";

                main.post(() -> {
                    if (wallet != current || !currentWatch.equals(watchAddress)) {
                        finishBusy();
                        return;
                    }
                    applyStatus(status, blocks, spvSummary);
                    if (balance != null) {
                        applyBalance(balance);
                    } else {
                        balanceLoaded = false;
                        walletBalance.setText("—");
                        walletNonce.setText("nonce: —");
                    }
                    renderActivity(activity, account);
                    statusText.setText(spvSummary.startsWith("SPV verified")
                            ? "Synced with the network"
                            : "Sync in progress…");
                    finishBusy();
                });
            } catch (Exception error) {
                main.post(() -> {
                    statusText.setText("Sync in progress…");
                    chainText.setText("Sync in progress…");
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

    private void applyStatus(JSONObject status, JSONArray blocks, String spvSummary) {
        StringBuilder text = new StringBuilder();
        long height = status.optLong("height");
        text.append("network ").append(status.optString("network", "?"))
                .append(" · protocol ").append(status.optInt("protocol"))
                .append("\nheight ").append(height)
                .append(" · bits ").append(status.optInt("bits"))
                .append(" · difficulty ").append(status.optDouble("difficulty"))
                .append(" · mempool ").append(status.optLong("mempool"))
                .append(" · peers ").append(status.optLong("peers"))
                .append(" · connected ").append(status.optLong("connected_peers"))
                .append("\ntip ").append(status.optString("tip", "—"));
        text.append("\nminer ").append(status.optString("miner", "—"));
        text.append("\nonion ").append(status.optString("onion", "—"))
                .append(":").append(status.optInt("onion_port", 80));
        text.append("\n").append(spvSummary);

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

    private void renderActivity(JSONArray activity, String address) {
        if (address == null) {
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
            boolean incoming = address.equals(tx.optString("to"));
            String sign = incoming ? "+" : "−";
            String other = incoming ? tx.optString("from") : tx.optString("to");
            String where = tx.optBoolean("pending") ? "pending" : "block " + tx.optLong("block");
            String proof = "verified".equals(tx.optString("spv"))
                    ? "SPV ✓ (" + tx.optLong("confirmations") + " conf)"
                    : tx.has("spv") ? "SPV ! " + tx.optString("spv") : "SPV …";
            text.append(sign).append(SvcWallet.formatUnits(tx.optLong("amount"))).append(" SVC  ")
                    .append(where).append("  ").append(proof).append("  ")
                    .append(formatTime(tx.optLong("timestamp")))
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
        showCreateWalletDialog();
    }

    /** First-run / New-wallet dialog: custom name + password (with confirm). */
    private void showCreateWalletDialog() {
        LinearLayout box = verticalForm();
        EditText name = formInput(box, "Wallet name", "My SaveCoins", false);
        EditText password = formInput(box, "Password (min 6 characters)", "", true);
        EditText confirm = formInput(box, "Confirm password", "", true);

        new AlertDialog.Builder(this)
                .setTitle("Create encrypted wallet")
                .setMessage("Choose a name and a password. The key is sealed with this password and can also be unlocked with fingerprint / device credential.")
                .setView(box)
                .setPositiveButton("Create", (dialog, which) -> {
                    String walletName = name.getText().toString().trim();
                    if (walletName.isEmpty()) {
                        walletName = "My SaveCoins";
                    }
                    String pw = password.getText().toString();
                    if (pw.length() < 6) {
                        toast("Password must be at least 6 characters");
                        showCreateWalletDialog();
                        return;
                    }
                    if (!pw.equals(confirm.getText().toString())) {
                        toast("Passwords do not match");
                        showCreateWalletDialog();
                        return;
                    }
                    final String finalName = walletName;
                    toast("Creating a P-521 key on this device …");
                    executor.execute(() -> {
                        try {
                            SvcWallet generated = SvcWallet.generate(finalName);
                            store.createEncrypted(generated, pw);
                            main.post(() -> {
                                onWalletUnlocked(generated);
                                toast("Encrypted wallet created.");
                                log("new wallet " + generated.getAddress());
                                showBackupWarning();
                            });
                        } catch (Exception error) {
                            main.post(() -> {
                                toast("Wallet creation failed.");
                                log("create: " + error.getMessage());
                            });
                        }
                    });
                })
                .setNegativeButton("Cancel", null)
                .show();
    }

    // Biometric-first unlock; the app password is only offered as a fallback
    // after repeated failed biometric attempts (or when biometrics are unusable).
    private int biometricFailures = 0;
    private static final int PASSWORD_AFTER_FAILURES = 3;

    /** Launch gate for an encrypted wallet: biometrics by default. */
    private void promptUnlock() {
        biometricFailures = 0;
        startBiometricUnlock();
    }

    /** Shown when the biometric prompt is dismissed without success. */
    private void showUnlockRetryDialog() {
        boolean allowPassword = biometricFailures >= PASSWORD_AFTER_FAILURES;
        AlertDialog.Builder builder = new AlertDialog.Builder(this)
                .setTitle("Wallet locked")
                .setMessage(allowPassword
                        ? "Biometric verification failed repeatedly. You can retry or use your password."
                        : "Verify your fingerprint to continue.")
                .setCancelable(false)
                .setPositiveButton("Try fingerprint", (d, w) -> startBiometricUnlock());
        if (allowPassword) {
            builder.setNegativeButton("Use password", (d, w) -> showPasswordUnlockDialog());
        } else {
            builder.setNegativeButton("Cancel", null);
        }
        builder.show();
    }

    private void showPasswordUnlockDialog() {
        final EditText password = new EditText(this);
        password.setHint("Wallet password");
        password.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD);
        new AlertDialog.Builder(this)
                .setTitle("Unlock with password")
                .setView(password)
                .setPositiveButton("Unlock", (d, w) -> {
                    final String pw = password.getText().toString();
                    executor.execute(() -> {
                        try {
                            SvcWallet unlocked = store.unlockWithPassword(pw);
                            main.post(() -> {
                                onWalletUnlocked(unlocked);
                                toast("Wallet unlocked.");
                            });
                        } catch (Exception error) {
                            main.post(() -> {
                                toast("Wrong password or corrupted wallet");
                                log("unlock password: " + error.getMessage());
                                showPasswordUnlockDialog();
                            });
                        }
                    });
                })
                .setNegativeButton("Use biometrics", (d, w) -> startBiometricUnlock())
                .show();
    }

    private void startBiometricUnlock() {
        try {
            // App-level biometric gate. The Keystore DEK key itself does not
            // require per-use auth, so a plain BIOMETRIC_STRONG prompt is enough
            // and works consistently across API 26-35. The app password is the
            // explicit fallback after repeated failures.
            int authenticators =
                    androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_STRONG;
            androidx.biometric.BiometricManager manager =
                    androidx.biometric.BiometricManager.from(this);
            if (manager.canAuthenticate(authenticators)
                    != androidx.biometric.BiometricManager.BIOMETRIC_SUCCESS) {
                // No enrolled biometric / hardware unavailable: password is the
                // only usable factor on this device.
                showPasswordUnlockDialog();
                return;
            }
            androidx.biometric.BiometricPrompt prompt = new androidx.biometric.BiometricPrompt(
                    this,
                    androidx.core.content.ContextCompat.getMainExecutor(this),
                    new androidx.biometric.BiometricPrompt.AuthenticationCallback() {
                        @Override
                        public void onAuthenticationSucceeded(
                                androidx.biometric.BiometricPrompt.AuthenticationResult result) {
                            executor.execute(() -> {
                                try {
                                    SvcWallet unlocked = store.unlockWithBiometric();
                                    main.post(() -> {
                                        biometricFailures = 0;
                                        onWalletUnlocked(unlocked);
                                        toast("Wallet unlocked.");
                                    });
                                } catch (Exception error) {
                                    main.post(() -> {
                                        toast("Could not unlock with biometrics");
                                        log("biometric unlock: " + error.getMessage());
                                        showPasswordUnlockDialog();
                                    });
                                }
                            });
                        }

                        @Override
                        public void onAuthenticationFailed() {
                            biometricFailures++;
                            if (biometricFailures == PASSWORD_AFTER_FAILURES) {
                                toast("Too many attempts — password unlock is now available");
                            }
                        }

                        @Override
                        public void onAuthenticationError(int errorCode, CharSequence errString) {
                            boolean lockout =
                                    errorCode == androidx.biometric.BiometricPrompt.ERROR_LOCKOUT
                                    || errorCode == androidx.biometric.BiometricPrompt.ERROR_LOCKOUT_PERMANENT;
                            boolean dismissed =
                                    errorCode == androidx.biometric.BiometricPrompt.ERROR_USER_CANCELED
                                    || errorCode == androidx.biometric.BiometricPrompt.ERROR_NEGATIVE_BUTTON
                                    || errorCode == androidx.biometric.BiometricPrompt.ERROR_CANCELED;
                            if (lockout || biometricFailures >= PASSWORD_AFTER_FAILURES) {
                                showPasswordUnlockDialog();
                            } else if (dismissed) {
                                showUnlockRetryDialog();
                            } else {
                                toast(String.valueOf(errString));
                                showUnlockRetryDialog();
                            }
                        }
                    });
            androidx.biometric.BiometricPrompt.PromptInfo info =
                    new androidx.biometric.BiometricPrompt.PromptInfo.Builder()
                            .setTitle("Unlock SaveCoins")
                            .setSubtitle("Verify your fingerprint")
                            .setNegativeButtonText("Cancel")
                            .setAllowedAuthenticators(authenticators)
                            .build();
            prompt.authenticate(info);
        } catch (Exception error) {
            log("biometric setup: " + error.getMessage());
            showPasswordUnlockDialog();
        }
    }

    /** Migrate a pre-0.7.2 wallet into the password+biometric v2 format. */
    private void promptLegacyMigration() {
        LinearLayout box = verticalForm();
        EditText name = formInput(box, "Wallet name", storeNameOr("My SaveCoins"), false);
        EditText existingKey = formInput(box,
                "Existing private key (132 hex) — leave blank if this device still has it",
                "", true);
        EditText password = formInput(box, "New password (min 6 characters)", "", true);
        EditText confirm = formInput(box, "Confirm new password", "", true);

        new AlertDialog.Builder(this)
                .setTitle("Upgrade wallet encryption")
                .setMessage("An older wallet was found. Set a password to re-encrypt it; fingerprint / device credential unlock is enabled automatically.")
                .setView(box)
                .setCancelable(false)
                .setPositiveButton("Upgrade", (dialog, which) -> {
                    String pw = password.getText().toString();
                    if (pw.length() < 6 || !pw.equals(confirm.getText().toString())) {
                        toast("Passwords must match and be at least 6 characters");
                        promptLegacyMigration();
                        return;
                    }
                    final String walletName = name.getText().toString().trim();
                    final String key = existingKey.getText().toString().trim();
                    executor.execute(() -> {
                        try {
                            SvcWallet migrated = store.migrateLegacy(
                                    key.isEmpty() ? null : key,
                                    walletName.isEmpty() ? "My SaveCoins" : walletName,
                                    pw);
                            main.post(() -> {
                                onWalletUnlocked(migrated);
                                toast("Wallet upgraded and encrypted.");
                                log("migrated legacy wallet " + migrated.getAddress());
                            });
                        } catch (Exception error) {
                            main.post(() -> {
                                toast("Upgrade failed: " + error.getMessage());
                                log("migration: " + error.getMessage());
                                promptLegacyMigration();
                            });
                        }
                    });
                })
                .setNegativeButton("Start fresh", (d, w) -> {
                    store.clear();
                    showCreateWalletDialog();
                })
                .show();
    }

    private String storeNameOr(String fallback) {
        try {
            String name = store.getStoredName();
            return name == null || name.isEmpty() ? fallback : name;
        } catch (Exception ignored) {
            return fallback;
        }
    }

    private LinearLayout verticalForm() {
        LinearLayout box = new LinearLayout(this);
        box.setOrientation(LinearLayout.VERTICAL);
        int pad = (int) (20 * getResources().getDisplayMetrics().density);
        box.setPadding(pad, pad / 2, pad, 0);
        return box;
    }

    private EditText formInput(LinearLayout box, String hint, String initial, boolean password) {
        EditText input = new EditText(this);
        input.setHint(hint);
        if (initial != null && !initial.isEmpty()) {
            input.setText(initial);
        }
        if (password) {
            input.setInputType(InputType.TYPE_CLASS_TEXT
                    | InputType.TYPE_TEXT_VARIATION_PASSWORD);
        } else {
            input.setInputType(InputType.TYPE_CLASS_TEXT
                    | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        }
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT);
        params.topMargin = (int) (10 * getResources().getDisplayMetrics().density);
        input.setLayoutParams(params);
        box.addView(input);
        return input;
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
                final SvcWallet imported = trimmed.startsWith("{")
                        ? SvcWallet.fromJson(trimmed, "android")
                        : SvcWallet.fromSecret(trimmed, "android");
                main.post(() -> showPasswordSetupForImport(imported));
            } catch (Exception error) {
                main.post(() -> {
                    toast("Invalid key or wallet backup");
                    log("import parse: " + error.getMessage());
                });
            }
        });
    }

    /** Ask for a password, then seal an imported key with the v2 format. */
    private void showPasswordSetupForImport(final SvcWallet imported) {
        LinearLayout box = verticalForm();
        EditText password = formInput(box, "Password (min 6 characters)", "", true);
        EditText confirm = formInput(box, "Confirm password", "", true);
        new AlertDialog.Builder(this)
                .setTitle("Encrypt imported wallet")
                .setMessage("Choose a password; fingerprint / device credential unlock is enabled automatically.")
                .setView(box)
                .setPositiveButton("Encrypt & save", (d, w) -> {
                    String pw = password.getText().toString();
                    if (pw.length() < 6 || !pw.equals(confirm.getText().toString())) {
                        toast("Passwords must match and be at least 6 characters");
                        return;
                    }
                    executor.execute(() -> {
                        try {
                            store.createEncrypted(imported, pw);
                            main.post(() -> {
                                onWalletUnlocked(imported);
                                toast("Wallet imported and encrypted.");
                                log("imported wallet " + imported.getAddress());
                                showBackupWarning();
                            });
                        } catch (Exception error) {
                            main.post(() -> {
                                toast("Could not encrypt imported wallet");
                                log("import save: " + error.getMessage());
                            });
                        }
                    });
                })
                .setNegativeButton("Cancel", null)
                .show();
    }

    private void confirmForgetKey() {
        if (wallet == null) {
            toast("No signing key loaded");
            return;
        }
        new AlertDialog.Builder(this)
                .setTitle("Remove the spending key from this device?")
                .setMessage("Export your wallet JSON first if this key holds funds. "
                        + "After removal this device keeps only the address and public key "
                        + "in watch-only mode: it can monitor balance and create unsigned "
                        + "transfers, but cannot sign them.")
                .setPositiveButton("Remove key", (dialog, which) -> {
                    store.forgetKey();
                    wallet = null;
                    watchAddress = store.getWatchAddress();
                    watchPublicKey = store.getWatchPublicKey();
                    balanceLoaded = false;
                    balanceUnits = 0;
                    nextNonce = 0;
                    updateWalletUi();
                    toast("Watch-only mode; import a key to sign.");
                    log("switched to watch-only " + shortAddress(watchAddress));
                    refreshAll();
                })
                .setNegativeButton("Cancel", null)
                .show();
    }

    private void copyAddress() {
        String address = activeAddress();
        if (address == null) {
            toast("No wallet yet");
            return;
        }
        copyText("SaveCoins address", address);
        toast("Address copied");
    }

    private void copyText(String label, String value) {
        ClipboardManager clipboard = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
        clipboard.setPrimaryClip(ClipData.newPlainText(label, value));
    }

    private void showAddressQr() {
        String address = activeAddress();
        if (address == null) {
            toast("No wallet yet");
            return;
        }
        showQrDialog("Receive SVC", address, address, "Copy address");
    }

    private void showPaymentRequestQr() {
        String address = activeAddress();
        if (address == null) {
            toast("No wallet yet");
            return;
        }
        String uri = "svc:" + address;
        String amountText = ((EditText) findViewById(R.id.amount)).getText().toString().trim();
        if (!amountText.isEmpty()) {
            try {
                long units = SvcWallet.parseUnits(amountText);
                if (units <= 0) {
                    toast("Amount must be greater than zero");
                    return;
                }
                uri += "?amount=" + units;
            } catch (IllegalArgumentException error) {
                toast(error.getMessage());
                return;
            }
        }
        try {
            SvcPayment request = SvcPayment.parse(uri);
            showQrDialog("Payment request", request.toUri(), request.toUri(), "Copy request");
        } catch (IllegalArgumentException error) {
            toast(error.getMessage());
        }
    }

    /** Show a payload as a QR code with a text-copy fallback for long envelopes. */
    private void showQrDialog(String title, String description, String payload, String copyLabel) {
        try {
            Map<EncodeHintType, Object> hints = new EnumMap<>(EncodeHintType.class);
            hints.put(EncodeHintType.ERROR_CORRECTION,
                    payload.length() <= 300 ? ErrorCorrectionLevel.M : ErrorCorrectionLevel.L);
            hints.put(EncodeHintType.MARGIN, 1);
            BitMatrix matrix = new QRCodeWriter().encode(
                    payload, BarcodeFormat.QR_CODE, 900, 900, hints);
            Bitmap bitmap = Bitmap.createBitmap(matrix.getWidth(), matrix.getHeight(),
                    Bitmap.Config.ARGB_8888);
            for (int y = 0; y < matrix.getHeight(); y++) {
                for (int x = 0; x < matrix.getWidth(); x++) {
                    bitmap.setPixel(x, y, matrix.get(x, y) ? Color.BLACK : Color.WHITE);
                }
            }
            ImageView image = new ImageView(this);
            image.setImageBitmap(bitmap);
            image.setAdjustViewBounds(true);
            image.setPadding(16, 16, 16, 16);
            new AlertDialog.Builder(this)
                    .setTitle(title)
                    .setMessage(description)
                    .setView(image)
                    .setPositiveButton(copyLabel, (dialog, which) -> {
                        copyText(title, payload);
                        toast("Copied");
                    })
                    .setNegativeButton("Close", null)
                    .show();
        } catch (WriterException error) {
            log("qr: " + error.getMessage());
            TextView body = new TextView(this);
            body.setText(payload);
            body.setTextIsSelectable(true);
            body.setTypeface(Typeface.MONOSPACE);
            body.setTextSize(11);
            ScrollView scroll = new ScrollView(this);
            scroll.addView(body);
            new AlertDialog.Builder(this)
                    .setTitle(title + " (copy text)")
                    .setMessage("This payload is too large for a single QR code.")
                    .setView(scroll)
                    .setPositiveButton(copyLabel, (dialog, which) -> {
                        copyText(title, payload);
                        toast("Copied");
                    })
                    .setNegativeButton("Close", null)
                    .show();
        }
    }

    private void renderContacts() {
        contactListContainer.removeAllViews();
        contactEmpty.setVisibility(contacts.isEmpty() ? View.VISIBLE : View.GONE);
        for (WalletStore.Contact contact : contacts) {
            LinearLayout row = new LinearLayout(this);
            row.setOrientation(LinearLayout.HORIZONTAL);
            Button pick = new Button(this);
            String label = contact.name.isEmpty()
                    ? shortAddress(contact.address)
                    : contact.name + " · " + shortAddress(contact.address);
            pick.setText(label);
            LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(
                    0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f);
            row.addView(pick, params);
            final String address = contact.address;
            pick.setOnClickListener(view -> {
                ((EditText) findViewById(R.id.toAddress)).setText(address);
                toast("Recipient set to "
                        + (contact.name.isEmpty() ? shortAddress(address) : contact.name));
            });

            Button remove = new Button(this);
            remove.setText("×");
            remove.setOnClickListener(view -> removeContact(address));
            row.addView(remove, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT));
            contactListContainer.addView(row);
        }
    }

    private void saveContact() {
        String address = ((EditText) findViewById(R.id.toAddress)).getText()
                .toString().trim().toLowerCase(Locale.ROOT);
        if (!SvcWallet.isValidAddress(address)) {
            toast("Enter a valid recipient address first");
            return;
        }
        EditText nameView = findViewById(R.id.contactName);
        String name = nameView.getText().toString().trim();
        boolean updated = false;
        for (int i = 0; i < contacts.size(); i++) {
            if (contacts.get(i).address.equals(address)) {
                contacts.set(i, new WalletStore.Contact(
                        name.isEmpty() ? contacts.get(i).name : name, address));
                updated = true;
                break;
            }
        }
        if (!updated) {
            contacts.add(new WalletStore.Contact(name, address));
        }
        store.setContacts(contacts);
        contacts = store.getContacts();
        renderContacts();
        nameView.setText("");
        toast(updated ? "Contact updated" : "Contact saved");
    }

    private void removeContact(String address) {
        contacts.removeIf(contact -> contact.address.equals(address));
        store.setContacts(contacts);
        renderContacts();
        toast("Contact removed");
    }

    private static final int REQ_CAMERA = 7101;
    private static final int REQ_SCAN = 7102;

    private void scanAddress() {
        scanHandler = this::handleAddressScan;
        requestCameraAndScan("Scan a SaveCoins address");
    }

    private void chooseScanOrPaste(String title, Consumer<String> handler) {
        String[] choices = {"Scan QR", "Paste JSON"};
        new AlertDialog.Builder(this)
                .setTitle(title)
                .setItems(choices, (dialog, which) -> {
                    if (which == 0) {
                        scanHandler = handler;
                        requestCameraAndScan(title);
                    } else {
                        showPasteDialog(title, handler);
                    }
                })
                .setNegativeButton("Cancel", null)
                .show();
    }

    private void showPasteDialog(String title, Consumer<String> handler) {
        EditText input = new EditText(this);
        input.setHint("Paste transaction JSON");
        input.setInputType(InputType.TYPE_CLASS_TEXT
                | InputType.TYPE_TEXT_FLAG_MULTI_LINE
                | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        input.setMinLines(5);
        input.setMaxLines(14);
        new AlertDialog.Builder(this)
                .setTitle(title)
                .setMessage("Scan or paste the payload from the other device.")
                .setView(input)
                .setPositiveButton("Continue", (dialog, which) -> {
                    try {
                        handler.accept(input.getText().toString());
                    } catch (Exception error) {
                        log(title + ": " + error.getMessage());
                        toast(error.getMessage());
                    }
                })
                .setNegativeButton("Cancel", null)
                .show();
    }

    private void handleAddressScan(String contents) {
        SvcPayment request = SvcPayment.parse(contents);
        ((EditText) findViewById(R.id.toAddress)).setText(request.address);
        if (request.amount != null) {
            ((EditText) findViewById(R.id.amount))
                    .setText(SvcWallet.formatUnits(request.amount));
        }
        String details = request.note != null ? request.note
                : request.label != null ? request.label : "";
        toast(request.amount == null
                ? "Recipient scanned" + (details.isEmpty() ? "" : ": " + details)
                : "Payment request scanned: " + SvcWallet.formatUnits(request.amount)
                        + " SVC" + (details.isEmpty() ? "" : " · " + details));
    }

    private void requestCameraAndScan(String prompt) {
        if (getPackageManager().hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)
                && checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[]{Manifest.permission.CAMERA}, REQ_CAMERA);
            return;
        }
        launchScanner(prompt);
    }

    private void launchScanner(String prompt) {
        try {
            ScanOptions options = new ScanOptions()
                    .setDesiredBarcodeFormats(ScanOptions.QR_CODE)
                    .setPrompt(prompt)
                    .setBeepEnabled(false)
                    .setOrientationLocked(true);
            startActivityForResult(options.createScanIntent(this), REQ_SCAN);
        } catch (Throwable error) {
            log("scan: " + error);
            toast("QR scanner unavailable: " + String.valueOf(error.getMessage()));
        }
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (requestCode == REQ_CAMERA) {
            if (grantResults.length > 0 && grantResults[0] == PackageManager.PERMISSION_GRANTED) {
                launchScanner("Scan a SaveCoins QR code");
            } else {
                toast("Camera permission is needed to scan a QR code");
            }
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        if (requestCode != REQ_SCAN) {
            super.onActivityResult(requestCode, resultCode, data);
            return;
        }
        Consumer<String> handler = scanHandler == null ? this::handleAddressScan : scanHandler;
        scanHandler = null;
        try {
            ScanIntentResult result = data == null
                    ? null
                    : ScanIntentResult.parseActivityResult(resultCode, data);
            String contents = result == null ? null : result.getContents();
            if (contents == null) {
                if (resultCode != RESULT_CANCELED) {
                    toast("No QR code was scanned");
                }
                return;
            }
            handler.accept(contents);
        } catch (Throwable error) {
            log("scan result: " + error);
            toast("Could not read the QR code: " + String.valueOf(error.getMessage()));
        }
    }

    private void startMining() {
        if (wallet == null) {
            toast("Create or import a wallet first");
            return;
        }
        MiningEngine engine = MiningEngine.get();
        if (engine.isMining()) {
            return;
        }
        applySettings(false);
        final String url = nodeUrl;
        final String token = nodeToken;
        String requested = miningAddressView.getText().toString().trim().toLowerCase(Locale.ROOT);
        final String miner;
        if (requested.isEmpty()) {
            miner = wallet.getAddress();
        } else if (SvcWallet.isValidAddress(requested)) {
            miner = requested;
        } else {
            toast("Miner address must be svc1 followed by 128 lowercase hex characters");
            return;
        }
        // Persist so the foreground service resumes mining after a restart.
        store.setMinerAddress(miner);
        store.setMiningEnabled(true);
        startMiningButton.setEnabled(false);
        stopMiningButton.setEnabled(true);
        miningText.setText("Fetching a mining template …");
        engine.start(url, token, miner);
        log("mining to " + miner);
    }

    private void stopMining() {
        store.setMiningEnabled(false);
        MiningEngine.get().stop();
        stopMiningButton.setEnabled(false);
        miningText.setText("Stopping after the current hash …");
    }

    /** Reflect the process-wide mining engine in the Activity's controls. */
    private void syncMiningUi() {
        if (miningText == null || startMiningButton == null || stopMiningButton == null) {
            return;
        }
        MiningEngine engine = MiningEngine.get();
        boolean active = engine.isMining();
        String status = engine.getStatus();
        if (active || (status != null && !"Mining stopped.".equals(status))) {
            miningText.setText(status);
        }
        startMiningButton.setEnabled(wallet != null && !active);
        stopMiningButton.setEnabled(active);
    }

    private void installMiningListener() {
        MiningEngine.get().setListener(new MiningEngine.Listener() {
            @Override
            public void onStatus(final String status) {
                main.post(() -> {
                    if (!isFinishing() && !isDestroyed() && miningText != null) {
                        miningText.setText(status);
                    }
                });
            }

            @Override
            public void onBlockMined(final long index, final long totalHashes) {
                main.post(() -> {
                    log("mined block #" + index);
                    refreshAll();
                });
            }

            @Override
            public void onStopped(final String finalStatus) {
                main.post(() -> syncMiningUi());
            }
        });
    }

    /**
     * Ask once for background operation: the foreground notification is the
     * actual keep-alive for the node/miner; the battery exemption prevents
     * Doze from throttling long sync/mining sessions when the UI is closed.
     */
    private void maybeRequestBackgroundConsent() {
        maybeRequestNotificationPermission();
        if (store.hasBackgroundConsent()) {
            return;
        }
        new AlertDialog.Builder(this)
                .setTitle("Keep node & mining running?")
                .setMessage("SaveCoins runs an embedded P2P node and can mine blocks. "
                        + "Allow the persistent notification and unrestricted battery use so "
                        + "syncing and mining continue in the background after you close the app. "
                        + "You can change this later in Android settings.")
                .setPositiveButton("Allow background", (dialog, which) -> {
                    store.setBackgroundConsent(true);
                    maybeRequestNotificationPermission();
                    requestBatteryOptimizationExemption();
                })
                .setNegativeButton("Only while open", (dialog, which) ->
                        store.setBackgroundConsent(false))
                .setCancelable(false)
                .show();
    }

    private void maybeRequestNotificationPermission() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU
                && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                        != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, 1001);
        }
    }

    private void requestBatteryOptimizationExemption() {
        try {
            android.os.PowerManager power =
                    (android.os.PowerManager) getSystemService(POWER_SERVICE);
            String pkg = getPackageName();
            if (power != null && power.isIgnoringBatteryOptimizations(pkg)) {
                return;
            }
            Intent intent = new Intent(
                    android.provider.Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                    android.net.Uri.parse("package:" + pkg));
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            startActivity(intent);
        } catch (Exception error) {
            log("battery optimization prompt unavailable: " + error.getMessage());
        }
    }

    /** Fetch a template, search nonces, submit the block, and repeat. */
    private void mineLoop(String url, String token, String miner) {
        long totalHashes = 0;
        try {
            while (mining.get()) {
                NodeClient client = new NodeClient(url, token);
                JSONObject template;
                try {
                    template = client.template(miner);
                } catch (Exception error) {
                    main.post(() -> {
                        miningText.setText("Waiting for the node: " + error.getMessage());
                        log("mining template: " + error.getMessage());
                    });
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
                while (mining.get()) {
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
                        main.post(() -> miningText.setText("Mining block #" + index
                                + "\n" + hashes + " hashes · " + rate + " H/s"));
                        long now = System.currentTimeMillis();
                        if (now - lastTipCheck >= 5000) {
                            lastTipCheck = now;
                            try {
                                long tipHeight = client.status().optLong("height", index - 1);
                                if (tipHeight >= index) {
                                    main.post(() -> miningText.setText("Chain advanced to " + tipHeight
                                            + "; switching to next block …"));
                                    stale = true;
                                    break;
                                }
                            } catch (Exception ignored) {
                                // keep mining on transient node errors
                            }
                        }
                    }
                }
                if (!found && !stale) {
                    break;
                }
                if (stale) {
                    totalHashes += roundHashes;
                    continue;
                }
                totalHashes += roundHashes;
                final long minedHashes = totalHashes;
                main.post(() -> miningText.setText("Block #" + index + " found, submitting …"));
                try {
                    client.submitBlock(template);
                    main.post(() -> {
                        miningText.setText("Mined block #" + index + "\n"
                                + minedHashes + " hashes total");
                        log("mined block #" + index);
                        refreshAll();
                    });
                } catch (Exception error) {
                    final String message = String.valueOf(error.getMessage());
                    main.post(() -> {
                        miningText.setText("Block submit: " + message);
                        log("block submit: " + message);
                    });
                    if (message.toLowerCase(Locale.ROOT).contains("stale")) {
                        continue;
                    }
                    if (!sleepWhileMining(1500)) {
                        break;
                    }
                }
            }
        } catch (Exception error) {
            main.post(() -> {
                miningText.setText("Mining failed: " + error.getMessage());
                log("mining: " + error.getMessage());
            });
        } finally {
            main.post(() -> {
                mining.set(false);
                startMiningButton.setEnabled(wallet != null);
                stopMiningButton.setEnabled(false);
                if (miningText.getText().toString().startsWith("Stopping")) {
                    miningText.setText("Mining stopped.");
                }
            });
        }
    }

    private boolean sleepWhileMining(long millis) {
        long deadline = System.currentTimeMillis() + millis;
        while (mining.get() && System.currentTimeMillis() < deadline) {
            try {
                Thread.sleep(100);
            } catch (InterruptedException error) {
                return false;
            }
        }
        return mining.get();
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

        toast("Calculating the automatic fee …");
        executor.execute(() -> {
            try {
                NodeClient client = new NodeClient(url, token);
                JSONObject quote = client.fee(template);
                long fee = quote.getLong("fee");
                main.post(() -> showSendConfirmation(recipient, amount, fee, nonce, timestamp));
            } catch (Exception error) {
                main.post(() -> {
                    toast("Fee calculation failed: " + error.getMessage());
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
        toast("Signing transaction …");

        executor.execute(() -> {
            try {
                JSONObject tx = signer.signTransfer(to, amount, fee, nonce, timestamp);
                NodeClient client = new NodeClient(url, token);
                JSONObject result = client.submit(tx);
                main.post(() -> {
                    String id = result.optString("id", "accepted");
                    toast("Transaction submitted.");
                    log("broadcast " + id + " · " + SvcWallet.formatUnits(amount) + " SVC");
                    toast("Transaction submitted");
                    refreshAll();
                });
            } catch (Exception error) {
                main.post(() -> {
                    toast("Transaction failed: " + error.getMessage());
                    log("send: " + error.getMessage());
                    refreshAll();
                });
            }
        });
    }

    /** Step 1 of the air-gapped flow: prepare an unsigned transfer on an online device. */
    private void createUnsigned() {
        String sender = activeAddress();
        String publicKey = activePublicKey();
        if (sender == null || !SvcWallet.isValidAddress(sender) || publicKey.isEmpty()) {
            toast("Create or import a wallet, or use watch-only mode, first");
            return;
        }
        if (!balanceLoaded) {
            toast("Balance is not loaded yet");
            refreshAll();
            return;
        }
        String to = ((EditText) findViewById(R.id.toAddress)).getText()
                .toString().trim().toLowerCase(Locale.ROOT);
        if (!SvcWallet.isValidAddress(to)) {
            toast("Enter a valid recipient address in the Send card");
            return;
        }
        final long amount;
        try {
            amount = SvcWallet.parseUnits(((EditText) findViewById(R.id.amount))
                    .getText().toString());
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
        final long nonce = nextNonce;
        final long timestamp = System.currentTimeMillis() / 1000L;
        JSONObject template = new JSONObject();
        try {
            template.put("from", sender);
            template.put("to", to);
            template.put("amount", amount);
            template.put("fee", 0);
            template.put("nonce", nonce);
            template.put("timestamp", timestamp);
            template.put("public_key", publicKey);
            template.put("signature", "");
        } catch (Exception error) {
            toast("Could not prepare transfer: " + error.getMessage());
            return;
        }

        toast("Calculating the automatic fee …");
        executor.execute(() -> {
            try {
                JSONObject quote = new NodeClient(url, token).fee(template);
                JSONObject unsigned = SvcOfflineTx.unsigned(sender, publicKey, to,
                        amount, quote.getLong("fee"), nonce, timestamp);
                main.post(() -> {
                    toast("Unsigned transfer ready to move to an offline device.");
                    showQrDialog("Unsigned transfer",
                            "Send " + SvcWallet.formatUnits(amount) + " SVC to "
                                    + shortAddress(to) + "\nNonce " + nonce
                                    + "\nScan this on an offline device holding the signing key.",
                            unsigned.toString(), "Copy unsigned JSON");
                    log("prepared unsigned transfer to " + shortAddress(to));
                });
            } catch (Exception error) {
                main.post(() -> {
                    toast("Could not prepare unsigned transfer: " + error.getMessage());
                    log("unsigned: " + error.getMessage());
                    toast(error.getMessage());
                });
            }
        });
    }

    /** Step 2: sign an unsigned envelope with the local key, without contacting a node. */
    private void handleUnsignedInput(String text) {
        try {
            JSONObject unsigned = SvcOfflineTx.parse(text);
            if (!SvcOfflineTx.isUnsigned(unsigned)) {
                throw new IllegalArgumentException("expected an unsigned transfer request");
            }
            if (wallet == null) {
                toast("Import the signing key to sign offline");
                return;
            }
            JSONObject signed = SvcOfflineTx.sign(wallet, unsigned);
            SvcOfflineTx.verifySigned(signed);
            long amount = signed.optLong("amount");
            long fee = signed.optLong("fee");
            showQrDialog("Signed transaction",
                    "Signed locally (no network used).\n"
                            + "Send " + SvcWallet.formatUnits(amount) + " SVC to "
                            + shortAddress(signed.optString("to")) + "\n"
                            + "Automatic fee " + SvcWallet.formatUnits(fee) + " SVC\n"
                            + "Scan this on an online device to broadcast.",
                    signed.toString(), "Copy signed JSON");
            log("signed offline transfer to " + shortAddress(signed.optString("to")));
        } catch (Exception error) {
            log("offline sign: " + error.getMessage());
            toast(error.getMessage());
        }
    }

    /** Step 3: verify a signed transaction locally, then broadcast it. */
    private void handleSignedInput(String text) {
        final JSONObject signed = SvcOfflineTx.parse(text);
        SvcOfflineTx.verifySigned(signed);
        final String to = signed.optString("to");
        final long amount = signed.optLong("amount");
        final long fee = signed.optLong("fee");
        new AlertDialog.Builder(this)
                .setTitle("Broadcast signed transaction?")
                .setMessage("Verified locally against the sender's public key.\n"
                        + "From " + shortAddress(signed.optString("from")) + "\n"
                        + "To " + shortAddress(to) + "\n"
                        + "Amount " + SvcWallet.formatUnits(amount) + " SVC\n"
                        + "Fee " + SvcWallet.formatUnits(fee) + " SVC\n"
                        + "Nonce " + signed.optLong("nonce"))
                .setPositiveButton("Broadcast", (dialog, which) -> {
                    applySettings(false);
                    final String url = nodeUrl;
                    final String token = nodeToken;
                    toast("Broadcasting signed transaction …");
                    executor.execute(() -> {
                        try {
                            JSONObject result = new NodeClient(url, token).submit(signed);
                            main.post(() -> {
                                toast("Transaction submitted.");
                                log("broadcast offline " + result.optString("id", "accepted")
                                        + " · " + SvcWallet.formatUnits(amount) + " SVC");
                                toast("Transaction submitted");
                                refreshAll();
                            });
                        } catch (Exception error) {
                            main.post(() -> {
                                toast("Broadcast failed: " + error.getMessage());
                                log("offline broadcast: " + error.getMessage());
                                toast(error.getMessage());
                                refreshAll();
                            });
                        }
                    });
                })
                .setNegativeButton("Cancel", null)
                .show();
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

}
