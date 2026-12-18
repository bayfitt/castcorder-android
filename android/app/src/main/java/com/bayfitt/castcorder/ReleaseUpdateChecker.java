// SPDX-License-Identifier: 0BSD

package com.bayfitt.castcorder;

import android.content.Context;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;

/** Checks the validated release manifest against this installed package's versionCode. */
final class ReleaseUpdateChecker {
    private final ReleaseUpdateClient client = new ReleaseUpdateClient();

    UpdateCheckResult check(Context context) {
        try {
            GithubReleaseParser.UpdateRelease release = client.fetchLatest(context.getApplicationContext());
            if (!context.getPackageName().equals(release.packageName)) {
                return UpdateCheckResult.error("wrong_package");
            }
            PackageInfo installed = context.getPackageManager().getPackageInfo(context.getPackageName(), 0);
            long installedVersionCode = installed.getLongVersionCode();
            if (release.isNewerThan(installedVersionCode)) return UpdateCheckResult.available(release);
            return UpdateCheckResult.current(release);
        } catch (ReleaseUpdateClient.UpdateFailure failure) {
            return UpdateCheckResult.error(failure.code);
        } catch (PackageManager.NameNotFoundException missingPackage) {
            return UpdateCheckResult.error("installed_package_missing");
        } catch (RuntimeException unexpected) {
            return UpdateCheckResult.error("update_check_failed");
        }
    }
}
