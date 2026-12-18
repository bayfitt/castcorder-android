// SPDX-License-Identifier: 0BSD

package com.bayfitt.castcorder;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.util.regex.Pattern;

/** Parses and validates the public GitHub release API response and its small manifest asset. */
public final class GithubReleaseParser {
    public static final String DEFAULT_REPOSITORY = "bayfitt/castcorder-releases";
    public static final String MANIFEST_ASSET_NAME = "castcorder-update.json";
    public static final String EXPECTED_PACKAGE_NAME = "com.bayfitt.castcorder";

    private static final long MAX_VERSION_CODE = 0xffffffffL;
    private static final Pattern REPOSITORY = Pattern.compile(
        "[A-Za-z0-9](?:[A-Za-z0-9_.-]{0,98}[A-Za-z0-9])?/[A-Za-z0-9](?:[A-Za-z0-9_.-]{0,98}[A-Za-z0-9])?");
    private static final Pattern RELEASE_TAG = Pattern.compile("[A-Za-z0-9][A-Za-z0-9._+-]{0,127}");
    private static final Pattern APK_NAME = Pattern.compile("[A-Za-z0-9][A-Za-z0-9._-]{0,123}\\.apk");
    private static final Pattern VERSION_NAME = Pattern.compile("[A-Za-z0-9][A-Za-z0-9._+-]{0,127}");
    private static final Pattern SHA256 = Pattern.compile("[0-9a-f]{64}");
    private static final Pattern API_SHA256 = Pattern.compile("sha256:[0-9a-f]{64}");

    private GithubReleaseParser() {}

    public static String requireRepository(String repository) throws InvalidReleaseException {
        if (repository == null || !REPOSITORY.matcher(repository).matches()) {
            throw new InvalidReleaseException("invalid_repository", "Repository must be owner/repo");
        }
        return repository;
    }

    public static ReleaseReference parseLatestRelease(String repository, String json)
            throws InvalidReleaseException {
        requireRepository(repository);
        JSONObject root = parseObject(json, "malformed_release");
        String tag = stringField(root, "tag_name", "malformed_release", 128);
        if (!RELEASE_TAG.matcher(tag).matches() || ".".equals(tag) || "..".equals(tag)) {
            throw invalid("invalid_release_tag", "Release tag is not a safe path segment");
        }
        String expectedPage = releasePageUrl(repository, tag);
        String pageUrl = stringField(root, "html_url", "malformed_release", 512);
        if (!expectedPage.equals(pageUrl)) {
            throw invalid("invalid_release_url", "Release page URL did not match the configured repository");
        }

        JSONArray assets = root.optJSONArray("assets");
        if (assets == null) throw invalid("malformed_release", "Release assets were missing");
        Asset manifest = null;
        Asset apk = null;
        for (int index = 0; index < assets.length(); index++) {
            Object value = assets.opt(index);
            if (!(value instanceof JSONObject)) throw invalid("malformed_release", "Release asset was malformed");
            JSONObject item = (JSONObject) value;
            String name = stringField(item, "name", "malformed_release", 128);
            long id = integerField(item, "id", "malformed_release");
            if (id <= 0) throw invalid("malformed_release", "Release asset ID was invalid");
            long size = integerField(item, "size", "malformed_release");
            if (size <= 0) throw invalid("malformed_release", "Release asset size was invalid");
            String apiDigest = optionalString(item, "digest", "malformed_release", 80);
            if (apiDigest != null && !API_SHA256.matcher(apiDigest).matches()) {
                throw invalid("invalid_sha256", "GitHub asset digest was invalid");
            }
            String expectedAssetApiUrl = "https://api.github.com/repos/" + repository
                + "/releases/assets/" + id;
            String apiUrl = stringField(item, "url", "malformed_release", 512);
            if (!expectedAssetApiUrl.equals(apiUrl)) {
                throw invalid("invalid_asset_url", "Release asset API URL did not match the configured repository");
            }
            String expectedDownloadUrl = releaseAssetUrl(repository, tag, name);
            String downloadUrl = stringField(item, "browser_download_url", "malformed_release", 1024);
            if (!expectedDownloadUrl.equals(downloadUrl)) {
                throw invalid("invalid_asset_url", "Release asset URL did not match its release");
            }
            if (MANIFEST_ASSET_NAME.equals(name)) {
                if (manifest != null) throw invalid("malformed_release", "Release had multiple update manifests");
                if (size > 16 * 1024) throw invalid("invalid_manifest", "Update manifest asset exceeded the size limit");
                manifest = new Asset(id, name, apiUrl, downloadUrl, size, apiDigest);
            } else if (name.toLowerCase(java.util.Locale.ROOT).endsWith(".apk")) {
                if (!APK_NAME.matcher(name).matches()) {
                    throw invalid("invalid_apk_name", "APK filename was not a safe file name");
                }
                if (apk != null) throw invalid("malformed_release", "Release had multiple APK assets");
                apk = new Asset(id, name, apiUrl, downloadUrl, size, apiDigest);
            }
        }
        if (manifest == null) throw invalid("missing_manifest", "Release did not contain the update manifest");
        if (apk == null) throw invalid("missing_apk", "Release did not contain one APK asset");
        if (assets.length() != 2) throw invalid("malformed_release", "Release must contain only its manifest and one APK");
        return new ReleaseReference(repository, tag, pageUrl, manifest, apk);
    }

    public static UpdateRelease parseManifest(ReleaseReference release, String json)
            throws InvalidReleaseException {
        if (release == null) throw invalid("malformed_release", "Release reference was missing");
        if (json == null || json.length() > 16 * 1024) {
            throw invalid("invalid_manifest", "Update manifest exceeded the size limit");
        }
        JSONObject root = parseObject(json, "invalid_manifest");
        String packageName = stringField(root, "packageName", "invalid_manifest", 255);
        if (!EXPECTED_PACKAGE_NAME.equals(packageName)) {
            throw invalid("wrong_package", "Update manifest package did not match Castcorder");
        }
        long versionCode = integerField(root, "versionCode", "invalid_version");
        if (versionCode <= 0 || versionCode > MAX_VERSION_CODE) {
            throw invalid("invalid_version", "Update manifest versionCode was out of range");
        }
        String versionName = stringField(root, "versionName", "invalid_manifest", 128);
        if (!VERSION_NAME.matcher(versionName).matches()) {
            throw invalid("invalid_version", "Update manifest versionName was invalid");
        }
        String apkFileName = stringField(root, "apkFileName", "invalid_manifest", 128);
        if (!APK_NAME.matcher(apkFileName).matches() || !release.apk.name.equals(apkFileName)) {
            throw invalid("invalid_apk_name", "Update manifest APK did not match the release asset");
        }
        String sha256 = stringField(root, "sha256", "invalid_manifest", 64);
        if (!SHA256.matcher(sha256).matches()) {
            throw invalid("invalid_sha256", "Update manifest SHA-256 was invalid");
        }
        if (release.apk.apiDigest != null && !("sha256:" + sha256).equals(release.apk.apiDigest)) {
            throw invalid("sha256_mismatch", "Update manifest SHA-256 did not match GitHub's asset digest");
        }
        String tag = stringField(root, "tagName", "invalid_manifest", 128);
        if (!release.tag.equals(tag)) {
            throw invalid("wrong_release_tag", "Update manifest tag did not match the release");
        }
        return new UpdateRelease(packageName, versionCode, versionName, apkFileName, sha256,
            release.tag, release.pageUrl);
    }

    public static String releasePageUrl(String repository, String tag) {
        return "https://github.com/" + repository + "/releases/tag/" + tag;
    }

    public static String releaseAssetUrl(String repository, String tag, String assetName) {
        return "https://github.com/" + repository + "/releases/download/" + tag + "/" + assetName;
    }

    public static boolean isVerifiedReleasePage(String repository, String releaseUrl) {
        if (releaseUrl == null || releaseUrl.length() > 512) return false;
        try {
            requireRepository(repository);
            java.net.URI uri = java.net.URI.create(releaseUrl);
            if (!"https".equals(uri.getScheme()) || !"github.com".equals(uri.getHost())) return false;
            if (uri.getUserInfo() != null || uri.getPort() != -1 || uri.getQuery() != null || uri.getFragment() != null) return false;
            String prefix = "/" + repository + "/releases/tag/";
            if (!uri.getPath().startsWith(prefix)) return false;
            String tag = uri.getPath().substring(prefix.length());
            return RELEASE_TAG.matcher(tag).matches() && !".".equals(tag) && !"..".equals(tag)
                && releaseUrl.equals(releasePageUrl(repository, tag));
        } catch (IllegalArgumentException invalid) {
            return false;
        } catch (InvalidReleaseException invalid) {
            return false;
        }
    }

    private static JSONObject parseObject(String json, String errorCode)
            throws InvalidReleaseException {
        try {
            return new JSONObject(json);
        } catch (JSONException malformed) {
            throw invalid(errorCode, "JSON was malformed");
        }
    }

    private static String stringField(JSONObject object, String key, String code, int maxLength)
            throws InvalidReleaseException {
        Object value = object.opt(key);
        if (!(value instanceof String)) throw invalid(code, "Required string field was missing");
        String result = (String) value;
        if (result.isEmpty() || result.length() > maxLength) {
            throw invalid(code, "String field length was invalid");
        }
        return result;
    }

    private static String optionalString(JSONObject object, String key, String code, int maxLength)
            throws InvalidReleaseException {
        Object value = object.opt(key);
        if (value == null || value == JSONObject.NULL) return null;
        if (!(value instanceof String) || ((String) value).isEmpty() || ((String) value).length() > maxLength) {
            throw invalid(code, "Optional string field was invalid");
        }
        return (String) value;
    }

    private static long integerField(JSONObject object, String key, String code)
            throws InvalidReleaseException {
        Object value = object.opt(key);
        if (!(value instanceof Number) || value instanceof Double || value instanceof Float) {
            throw invalid(code, "Required integer field was missing");
        }
        return ((Number) value).longValue();
    }

    private static InvalidReleaseException invalid(String code, String message) {
        return new InvalidReleaseException(code, message);
    }

    private static final class Asset {
        final long id;
        final String name;
        final String apiUrl;
        final String downloadUrl;
        final long size;
        final String apiDigest;

        Asset(long id, String name, String apiUrl, String downloadUrl, long size, String apiDigest) {
            this.id = id;
            this.name = name;
            this.apiUrl = apiUrl;
            this.downloadUrl = downloadUrl;
            this.size = size;
            this.apiDigest = apiDigest;
        }
    }

    public static final class ReleaseReference {
        public final String repository;
        public final String tag;
        public final String pageUrl;
        public final String manifestApiUrl;
        public final String apkName;

        private final Asset manifest;
        private final Asset apk;
        public final String manifestDownloadUrl;

        private ReleaseReference(String repository, String tag, String pageUrl, Asset manifest, Asset apk) {
            this.repository = repository;
            this.tag = tag;
            this.pageUrl = pageUrl;
            this.manifest = manifest;
            this.apk = apk;
            this.manifestApiUrl = manifest.apiUrl;
            this.apkName = apk.name;
            this.manifestDownloadUrl = manifest.downloadUrl;
        }
    }

    public static final class UpdateRelease {
        public final String packageName;
        public final long versionCode;
        public final String versionName;
        public final String apkFileName;
        public final String sha256;
        public final String tag;
        public final String releaseUrl;

        private UpdateRelease(String packageName, long versionCode, String versionName,
                String apkFileName, String sha256, String tag, String releaseUrl) {
            this.packageName = packageName;
            this.versionCode = versionCode;
            this.versionName = versionName;
            this.apkFileName = apkFileName;
            this.sha256 = sha256;
            this.tag = tag;
            this.releaseUrl = releaseUrl;
        }

        public boolean isNewerThan(long installedVersionCode) {
            return versionCode > installedVersionCode;
        }
    }

    public static final class InvalidReleaseException extends Exception {
        public final String code;

        InvalidReleaseException(String code, String message) {
            super(message);
            this.code = code;
        }
    }
}
