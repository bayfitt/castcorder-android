// SPDX-License-Identifier: 0BSD

package com.bayfitt.castcorder;

import android.app.job.JobParameters;
import android.app.job.JobService;
import android.content.Context;
import android.os.Handler;
import android.os.Looper;

/** Daily background release lookup. Notification permission controls alerts, not this job. */
public final class UpdateCheckJobService extends JobService {
    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private JobParameters running;

    @Override
    public boolean onStartJob(final JobParameters params) {
        running = params;
        final Context appContext = getApplicationContext();
        new Thread(() -> {
            UpdateCheckResult result = new ReleaseUpdateChecker().check(appContext);
            mainHandler.post(() -> {
                if (running != params) return;
                running = null;
                UpdateNotifier.notifyIfAvailable(appContext, result);
                jobFinished(params, false);
            });
        }, "castcorder-release-check").start();
        return true;
    }

    @Override
    public boolean onStopJob(JobParameters params) {
        if (running == params) running = null;
        return true;
    }
}
