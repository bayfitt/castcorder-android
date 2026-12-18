// SPDX-License-Identifier: 0BSD

package com.bayfitt.castcorder;

import android.app.job.JobInfo;
import android.app.job.JobScheduler;
import android.content.ComponentName;
import android.content.Context;
import android.os.Build;

import java.util.concurrent.TimeUnit;

/** Installs one persisted daily network-constrained check without resetting its cadence on app launch. */
final class UpdateScheduler {
    static final int JOB_ID = 19037;

    private UpdateScheduler() {}

    static void ensureDaily(Context context) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.LOLLIPOP) return;
        JobScheduler scheduler = (JobScheduler) context.getSystemService(Context.JOB_SCHEDULER_SERVICE);
        if (scheduler == null || scheduler.getPendingJob(JOB_ID) != null) return;
        JobInfo job = new JobInfo.Builder(JOB_ID,
                new ComponentName(context, UpdateCheckJobService.class))
            .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
            .setPersisted(true)
            .setPeriodic(TimeUnit.HOURS.toMillis(24))
            .build();
        scheduler.schedule(job);
    }
}
