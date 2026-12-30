package eu.savecoin.wallet;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;
import android.util.Log;

import androidx.core.app.ServiceCompat;

import org.json.JSONObject;

import java.io.File;
import java.io.FileOutputStream;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;

/**
 * Foreground service hosting the embedded Rust svc-node. The node publishes a
 * Tor v3 onion service, bootstraps from node.savecoin.eu:9411, registers its
 * signed peer record there, and keeps syncing peer lists and the blockchain.
 */
public final class SvcNodeService extends Service {
    private static final String TAG = "SvcNodeService";
    private static final String CHANNEL_ID = "savecoins-node";
    private static final int NOTIFICATION_ID = 1;
    public static final String LOCAL_RPC = "http://127.0.0.1:9500";

    @Override
    public void onCreate() {
        super.onCreate();
        createChannel();
        Notification notification = new Notification.Builder(this, CHANNEL_ID)
                .setContentTitle("SaveCoins node & miner")
                .setContentText("P2P sync over Tor · local RPC 127.0.0.1:9500")
                .setSmallIcon(R.drawable.ic_launcher)
                .setOngoing(true)
                .build();
        // specialUse keeps the long-running P2P node/miner alive without the
        // Android 15 dataSync six-hour cap; the manifest declares its subtype.
        int foregroundType = Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE
                ? ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
                : 0;
        ServiceCompat.startForeground(this, NOTIFICATION_ID, notification, foregroundType);
        try {
            String token = getOrCreateRpcToken(this);
            String result = SvcNative.start(getFilesDir().getAbsolutePath(), token);
            JSONObject response = new JSONObject(result);
            if (!response.optBoolean("ok", false)) {
                Log.e(TAG, "native node failed: " + response.optString("error"));
            } else {
                resumeMiningIfEnabled(token);
            }
        } catch (Exception error) {
            Log.e(TAG, "could not start embedded node", error);
        }
    }

    /** Restart the background miner when the user previously enabled it. */
    private void resumeMiningIfEnabled(String token) {
        try {
            WalletStore store = new WalletStore(this);
            String miner = store.getMinerAddress();
            if (store.isMiningEnabled() && miner != null && !miner.isEmpty()
                    && !MiningEngine.get().isMining()) {
                MiningEngine.get().start(LOCAL_RPC, token, miner);
            }
        } catch (Exception error) {
            Log.w(TAG, "could not resume mining", error);
        }
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        return START_STICKY;
    }

    @Override
    public void onDestroy() {
        // Stopping the Tokio runtime may wait briefly for active peers to close.
        new Thread(() -> {
            try {
                SvcNative.stop();
            } catch (Throwable error) {
                Log.w(TAG, "native stop failed", error);
            }
        }, "svc-node-stop").start();
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    private void createChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            NotificationChannel channel = new NotificationChannel(
                    CHANNEL_ID, "SaveCoins local node", NotificationManager.IMPORTANCE_LOW);
            channel.setDescription("Embedded SaveCoins P2P node");
            NotificationManager manager = getSystemService(NotificationManager.class);
            if (manager != null) {
                manager.createNotificationChannel(channel);
            }
        }
    }

    /** Create/reuse the loopback RPC token shared with the Rust node. */
    public static String getOrCreateRpcToken(Context context) throws Exception {
        File file = new File(context.getFilesDir(), "rpc-token");
        if (file.exists()) {
            byte[] existing = java.nio.file.Files.readAllBytes(file.toPath());
            String token = new String(existing, StandardCharsets.UTF_8).trim();
            if (!token.isEmpty()) {
                return token;
            }
        }
        byte[] random = new byte[24];
        new SecureRandom().nextBytes(random);
        StringBuilder token = new StringBuilder(random.length * 2);
        for (byte value : random) {
            token.append(String.format("%02x", value & 0xff));
        }
        try (FileOutputStream out = new FileOutputStream(file)) {
            out.write(token.toString().getBytes(StandardCharsets.UTF_8));
        }
        // The files directory is app-private; keep the token file owner-only.
        file.setReadable(false, false);
        file.setReadable(true, true);
        file.setWritable(false, false);
        file.setWritable(true, true);
        return token.toString();
    }

    public static void start(Context context) {
        Intent intent = new Intent(context, SvcNodeService.class);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            context.startForegroundService(intent);
        } else {
            context.startService(intent);
        }
    }
}
