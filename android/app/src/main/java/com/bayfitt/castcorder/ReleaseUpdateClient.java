// SPDX-License-Identifier: 0BSD

package com.bayfitt.castcorder;

import android.content.Context;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URI;
import java.net.URL;
import java.net.URISyntaxException;
import java.net.SocketTimeoutException;
import java.util.Locale;

/** Anonymous, bounded GitHub release lookup. No credentials are embedded or requested. */
final class ReleaseUpdateClient {
    private static final String API_ROOT = "https://api.github.com/repos/";
    private static final String USER_AGENT = "Castcorder-Android-Update-Checker";
    private static final int CONNECT_TIMEOUT_MS = 10_000;
    private static final int READ_TIMEOUT_MS = 15_000;
    private static final int MAX_RELEASE_JSON_BYTES = 1024 * 1024;
    private static final int MAX_MANIFEST_BYTES = 16 * 1024;

    GithubReleaseParser.UpdateRelease fetchLatest(Context context) throws UpdateFailure {
        String repository = configuredRepository(context);
        String releaseJson = getText(API_ROOT + repository + "/releases/latest",
            "application/vnd.github+json", MAX_RELEASE_JSON_BYTES, false);
        GithubReleaseParser.ReleaseReference reference;
        try {
            reference = GithubReleaseParser.parseLatestRelease(repository, releaseJson);
        } catch (GithubReleaseParser.InvalidReleaseException invalid) {
            throw new UpdateFailure(invalid.code, invalid.getMessage());
        }

        String manifestJson = getText(reference.manifestDownloadUrl,
            "application/octet-stream", MAX_MANIFEST_BYTES, true);
        try {
            return GithubReleaseParser.parseManifest(reference, manifestJson);
        } catch (GithubReleaseParser.InvalidReleaseException invalid) {
            throw new UpdateFailure(invalid.code, invalid.getMessage());
        }
    }

    private static String configuredRepository(Context context) throws UpdateFailure {
        String repository;
        try {
            repository = context.getString(R.string.update_repository).trim();
        } catch (RuntimeException missingResource) {
            repository = GithubReleaseParser.DEFAULT_REPOSITORY;
        }
        try {
            return GithubReleaseParser.requireRepository(repository);
        } catch (GithubReleaseParser.InvalidReleaseException invalid) {
            throw new UpdateFailure(invalid.code, invalid.getMessage());
        }
    }

    static String getConfiguredRepository(Context context) throws UpdateFailure {
        return configuredRepository(context);
    }

    private static String getText(String address, String accept, int maxBytes, boolean allowAssetRedirects)
            throws UpdateFailure {
        HttpURLConnection connection = null;
        String currentAddress = address;
        try {
            for (int redirects = 0; redirects <= 3; redirects++) {
                URL url = new URL(currentAddress);
                connection = (HttpURLConnection) url.openConnection();
                connection.setRequestMethod("GET");
                connection.setConnectTimeout(CONNECT_TIMEOUT_MS);
                connection.setReadTimeout(READ_TIMEOUT_MS);
                connection.setInstanceFollowRedirects(false);
                connection.setRequestProperty("User-Agent", USER_AGENT);
                connection.setRequestProperty("Accept", accept);
                connection.setRequestProperty("X-GitHub-Api-Version", "2022-11-28");
                int status = connection.getResponseCode();
                if (status >= 300 && status <= 399) {
                    if (!allowAssetRedirects || redirects == 3) {
                        throw new UpdateFailure("github_redirect", "GitHub returned an unexpected redirect");
                    }
                    String location = connection.getHeaderField("Location");
                    if (location == null || !isAllowedAssetRedirect(currentAddress, location)) {
                        throw new UpdateFailure("github_redirect", "Release manifest redirect was not trusted");
                    }
                    currentAddress = new URL(new URL(currentAddress), location).toString();
                    connection.disconnect();
                    connection = null;
                    continue;
                }
                if (status != HttpURLConnection.HTTP_OK) {
                    String code = status == HttpURLConnection.HTTP_NOT_FOUND
                        ? "release_not_found" : "github_http_error";
                    throw new UpdateFailure(code, "GitHub returned HTTP " + status);
                }
                long declaredLength = connection.getContentLengthLong();
                if (declaredLength > maxBytes) {
                    throw new UpdateFailure("response_too_large", "GitHub response exceeded its size limit");
                }
                try (InputStream input = connection.getInputStream()) {
                    return new String(readBounded(input, maxBytes), java.nio.charset.StandardCharsets.UTF_8);
                }
            }
            throw new UpdateFailure("github_redirect", "Too many GitHub redirects");
        } catch (SocketTimeoutException timeout) {
            throw new UpdateFailure("timeout", "GitHub update check timed out");
        } catch (UpdateFailure failure) {
            throw failure;
        } catch (IOException | IllegalArgumentException error) {
            throw new UpdateFailure("network_error", "Could not retrieve the GitHub release");
        } finally {
            if (connection != null) connection.disconnect();
        }
    }

    private static byte[] readBounded(InputStream input, int maxBytes) throws IOException, UpdateFailure {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream(Math.min(maxBytes, 4096));
        byte[] buffer = new byte[4096];
        int count;
        while ((count = input.read(buffer)) != -1) {
            if (bytes.size() + count > maxBytes) {
                throw new UpdateFailure("response_too_large", "GitHub response exceeded its size limit");
            }
            bytes.write(buffer, 0, count);
        }
        return bytes.toByteArray();
    }

    private static boolean isAllowedAssetRedirect(String current, String location) {
        try {
            URL resolved = new URL(new URL(current), location);
            URI uri = resolved.toURI();
            String host = uri.getHost();
            if (!"https".equalsIgnoreCase(uri.getScheme()) || host == null || uri.getUserInfo() != null) return false;
            if (uri.getPort() != -1 && uri.getPort() != 443) return false;
            String lowerHost = host.toLowerCase(Locale.ROOT);
            if ("github.com".equals(lowerHost)) {
                URI source = new URI(current);
                return uri.getPath().equals(source.getPath()) && uri.getQuery() == null;
            }
            return "githubusercontent.com".equals(lowerHost)
                || lowerHost.endsWith(".githubusercontent.com");
        } catch (IOException | URISyntaxException | IllegalArgumentException invalid) {
            return false;
        }
    }

    static final class UpdateFailure extends Exception {
        final String code;

        UpdateFailure(String code, String message) {
            super(message);
            this.code = code;
        }
    }
}
