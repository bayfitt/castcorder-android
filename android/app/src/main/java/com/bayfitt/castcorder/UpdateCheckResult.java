// SPDX-License-Identifier: 0BSD

package com.bayfitt.castcorder;

import org.json.JSONException;
import org.json.JSONObject;

final class UpdateCheckResult {
    final String state;
    final String errorCode;
    final String versionName;
    final long versionCode;
    final String releaseUrl;

    private UpdateCheckResult(String state, String errorCode, String versionName,
            long versionCode, String releaseUrl) {
        this.state = state;
        this.errorCode = errorCode;
        this.versionName = versionName;
        this.versionCode = versionCode;
        this.releaseUrl = releaseUrl;
    }

    static UpdateCheckResult current(GithubReleaseParser.UpdateRelease release) {
        return new UpdateCheckResult("current", null, release.versionName, release.versionCode, release.releaseUrl);
    }

    static UpdateCheckResult available(GithubReleaseParser.UpdateRelease release) {
        return new UpdateCheckResult("available", null, release.versionName, release.versionCode, release.releaseUrl);
    }

    static UpdateCheckResult error(String code) {
        return new UpdateCheckResult("error", code == null ? "unknown_error" : code,
            null, 0, null);
    }

    boolean isAvailable() {
        return "available".equals(state);
    }

    JSONObject toJson() {
        JSONObject json = new JSONObject();
        try {
            json.put("state", state);
            if (errorCode != null) json.put("errorCode", errorCode);
            if (versionName != null) json.put("versionName", versionName);
            if (versionCode > 0) json.put("versionCode", versionCode);
            if (releaseUrl != null) json.put("releaseUrl", releaseUrl);
        } catch (JSONException impossible) {
            throw new IllegalStateException(impossible);
        }
        return json;
    }
}
