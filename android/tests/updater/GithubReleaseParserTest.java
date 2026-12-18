package com.bayfitt.castcorder;

/** Host-side tests for the public release feed contract. Run with assertions enabled. */
public final class GithubReleaseParserTest {
    private static final String REPO = "bayfitt/castcorder-releases";
    private static final String TAG = "v0.1.6";
    private static final String APK = "castcorder-0.1.6.apk";
    private static final String HASH = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    public static void main(String[] args) throws Exception {
        testValidReleaseAndVersionComparison();
        testMalformedRelease();
        testRejectsUntrustedReleaseAndAssetUrls();
        testRejectsMissingOrAmbiguousAssets();
        testRejectsInvalidManifestFields();
        testReleasePageAllowlist();
        System.out.println("GithubReleaseParser tests passed");
    }

    private static void testValidReleaseAndVersionComparison() throws Exception {
        GithubReleaseParser.ReleaseReference ref = GithubReleaseParser.parseLatestRelease(REPO, apiRelease());
        GithubReleaseParser.UpdateRelease update = GithubReleaseParser.parseManifest(ref, manifest());
        check(update.versionCode == 10520, "manifest versionCode");
        check("0.1.6".equals(update.versionName), "manifest versionName");
        check(update.isNewerThan(10519), "newer versionCode should be available");
        check(!update.isNewerThan(10520), "same versionCode should be current");
        check(!update.isNewerThan(10521), "older release should not be available");
        check(GithubReleaseParser.releasePageUrl(REPO, TAG).equals(update.releaseUrl), "verified release URL");
    }

    private static void testMalformedRelease() throws Exception {
        expectCode("malformed_release", () -> GithubReleaseParser.parseLatestRelease(REPO, "{"));
        expectCode("malformed_release", () -> GithubReleaseParser.parseLatestRelease(REPO,
            releaseJson("[null]")));
        expectCode("invalid_repository", () -> GithubReleaseParser.parseLatestRelease("https://evil.test/x", apiRelease()));
    }

    private static void testRejectsUntrustedReleaseAndAssetUrls() throws Exception {
        String badPage = apiRelease().replace(
            "https://github.com/" + REPO + "/releases/tag/" + TAG,
            "https://github.com.evil/" + REPO + "/releases/tag/" + TAG);
        expectCode("invalid_release_url", () -> GithubReleaseParser.parseLatestRelease(REPO, badPage));
        String badAsset = apiRelease().replace(
            "https://github.com/" + REPO + "/releases/download/" + TAG + "/" + APK,
            "https://attacker.test/" + APK);
        expectCode("invalid_asset_url", () -> GithubReleaseParser.parseLatestRelease(REPO, badAsset));
    }

    private static void testRejectsMissingOrAmbiguousAssets() throws Exception {
        expectCode("missing_apk", () -> GithubReleaseParser.parseLatestRelease(REPO,
            releaseJson("[" + manifestAsset() + "]")));
        String extraApk = apkAsset(3, "castcorder-old.apk") + "," + apkAsset(2, APK) + "," + manifestAsset();
        expectCode("malformed_release", () -> GithubReleaseParser.parseLatestRelease(REPO, releaseJson("[" + extraApk + "]")));
        String duplicateManifest = apkAsset(2, APK) + "," + manifestAsset() + "," + manifestAssetWithId(3);
        expectCode("malformed_release", () -> GithubReleaseParser.parseLatestRelease(REPO, releaseJson("[" + duplicateManifest + "]")));
    }

    private static void testRejectsInvalidManifestFields() throws Exception {
        GithubReleaseParser.ReleaseReference ref = GithubReleaseParser.parseLatestRelease(REPO, apiRelease());
        expectCode("wrong_package", () -> GithubReleaseParser.parseManifest(ref,
            manifest().replace("com.bayfitt.castcorder", "com.attacker.app")));
        expectCode("invalid_version", () -> GithubReleaseParser.parseManifest(ref,
            manifest().replace("10520", "10520.5")));
        expectCode("invalid_apk_name", () -> GithubReleaseParser.parseManifest(ref,
            manifest().replace(APK, "../castcorder.apk")));
        expectCode("invalid_sha256", () -> GithubReleaseParser.parseManifest(ref,
            manifest().replace(HASH, "bad")));
        expectCode("sha256_mismatch", () -> GithubReleaseParser.parseManifest(ref,
            manifest().replace(HASH, "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff")));
        expectCode("wrong_release_tag", () -> GithubReleaseParser.parseManifest(ref,
            manifest().replace(TAG, "v0.1.5")));
    }

    private static void testReleasePageAllowlist() {
        String allowed = "https://github.com/" + REPO + "/releases/tag/" + TAG;
        check(GithubReleaseParser.isVerifiedReleasePage(REPO, allowed), "official GitHub release page allowed");
        check(!GithubReleaseParser.isVerifiedReleasePage(REPO, "https://github.com.evil/" + REPO + "/releases/tag/" + TAG),
            "suffix host rejected");
        check(!GithubReleaseParser.isVerifiedReleasePage(REPO, "https://user@github.com/" + REPO + "/releases/tag/" + TAG),
            "userinfo rejected");
        check(!GithubReleaseParser.isVerifiedReleasePage(REPO, allowed + "?download=1"), "query rejected");
        check(!GithubReleaseParser.isVerifiedReleasePage(REPO, allowed + "#fragment"), "fragment rejected");
    }

    private static String apiRelease() {
        return releaseJson("[" + apkAsset(2, APK) + "," + manifestAsset() + "]");
    }

    private static String releaseJson(String assets) {
        return "{\"tag_name\":\"" + TAG + "\",\"html_url\":\"https://github.com/" + REPO
            + "/releases/tag/" + TAG + "\",\"assets\":" + assets + "}";
    }

    private static String apkAsset(long id, String name) {
        return "{\"id\":" + id + ",\"name\":\"" + name + "\",\"url\":\"https://api.github.com/repos/"
            + REPO + "/releases/assets/" + id + "\",\"size\":345678,\"digest\":\"sha256:" + HASH
            + "\",\"browser_download_url\":\"https://github.com/" + REPO
            + "/releases/download/" + TAG + "/" + name + "\"}";
    }

    private static String manifestAsset() {
        return manifestAssetWithId(1);
    }

    private static String manifestAssetWithId(long id) {
        return "{\"id\":" + id + ",\"name\":\"castcorder-update.json\",\"url\":\"https://api.github.com/repos/"
            + REPO + "/releases/assets/" + id + "\",\"size\":512,\"browser_download_url\":\"https://github.com/"
            + REPO + "/releases/download/" + TAG + "/castcorder-update.json\"}";
    }

    private static String manifest() {
        return "{\"packageName\":\"com.bayfitt.castcorder\",\"versionCode\":10520,"
            + "\"versionName\":\"0.1.6\",\"apkFileName\":\"" + APK + "\",\"sha256\":\"" + HASH
            + "\",\"tagName\":\"" + TAG + "\"}";
    }

    private static void expectCode(String expected, ThrowingAction action) throws Exception {
        try {
            action.run();
            throw new AssertionError("Expected error code " + expected);
        } catch (GithubReleaseParser.InvalidReleaseException failure) {
            check(expected.equals(failure.code), "expected " + expected + ", got " + failure.code);
        }
    }

    private static void check(boolean condition, String message) {
        if (!condition) throw new AssertionError(message);
    }

    private interface ThrowingAction {
        void run() throws Exception;
    }
}
