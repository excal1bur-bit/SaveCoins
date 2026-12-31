package eu.savecoin.wallet;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.os.Handler;
import android.os.Looper;

/**
 * Runs the SaveCoins release check when the device boots.
 */
public class UpdateReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
        Context appContext = context.getApplicationContext();
        if (appContext == null) {
            appContext = context;
        }
        final Context target = appContext;
        // The check performs network I/O, so it must not block the boot
        // receiver. Hop through the main looper (the existing pattern in
        // MainActivity) and run the check on a worker thread.
        new Handler(Looper.getMainLooper()).post(() -> {
            Thread check = new Thread(
                    () -> AutoUpdate.checkForUpdate(target),
                    "savecoins-update-check");
            check.start();
        });
    }
}
