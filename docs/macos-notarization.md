# macOS signing and notarization (Developer ID)

Stable macOS releases are signed with a **Developer ID Application**
certificate, with the hardened runtime, then **notarized** by Apple and
**stapled**, once the secrets below exist. Until then, and for every nightly,
PR build and manual run on a branch, the `.dmg` is signed ad hoc exactly as
before and a downloaded copy needs `xattr -cr /Applications/Workspacer.app`
once. The gate looks only at the ref, as Windows signing does, so a manual
(`workflow_dispatch`) run started on a `v*` tag without `nightly` is signed
and notarized like the tag push.

Nothing here is provisioned yet: there is no Developer ID certificate or
notary credential in the repository settings today.

## What the maintainer adds

GitHub → repo **Settings → Secrets and variables → Actions → Secrets**.

The certificate (all three required):

| Secret | Value |
| --- | --- |
| `APPLE_CERTIFICATE_P12_BASE64` | The "Developer ID Application" certificate **with its private key**, exported from Keychain Access as `.p12`, then `base64 -i cert.p12 \| pbcopy` |
| `APPLE_CERTIFICATE_PASSWORD` | The password chosen when exporting the `.p12` |
| `APPLE_TEAM_ID` | The 10-character Team ID (developer.apple.com → Membership). CI signs with the identity whose name ends in `(<Team ID>)` |

Notary credentials, one of two sets. The API key is preferred: it is not tied
to a person's Apple ID and survives password changes.

| Secret | Value |
| --- | --- |
| `APPLE_API_KEY_P8_BASE64` | An App Store Connect API key (App Store Connect → Users and Access → Integrations → Team Keys, role Developer), the downloaded `AuthKey_<id>.p8`, base64-encoded |
| `APPLE_API_KEY_ID` | That key's Key ID |
| `APPLE_API_ISSUER_ID` | The Issuer ID shown above the keys list |

or

| Secret | Value |
| --- | --- |
| `APPLE_ID` | The Apple ID email of a team member |
| `APPLE_APP_PASSWORD` | An app-specific password for it (account.apple.com → Sign-In and Security → App-Specific Passwords) |

With the certificate but neither notary set, the gate warns and the build
stays ad hoc: a Developer ID signature without notarization is still blocked
by Gatekeeper, so it would gain nothing.

## How CI signs

`.github/workflows/release.yml`:

1. The `gate` job decides `macos_signing`: `developer-id` when the ref is a
   `v*` tag (a tag push, or a manual run on that tag) and the run is not a
   nightly, with the certificate secrets and one notary set present;
   `adhoc` otherwise. It tests presence only and prints no secret.
2. Each `native-macos` leg (arm64 and x64) packages programs that
   `native-macos-build`, `native-macos-x64-tools` and `build` compiled, on
   machines without the certificate. It imports the `.p12` into a throwaway
   keychain in `$RUNNER_TEMP` with a random password, finds the Developer ID
   Application identity for `APPLE_TEAM_ID`, and stores the notary credentials
   in that keychain with `xcrun notarytool store-credentials` (which checks
   them with Apple). The decoded `.p12` and `.p8` are deleted at once.
3. `apps/native/scripts/package-macos.sh --no-build` gets the identity hash, keychain path
   and notary profile name through `WKS_MACOS_SIGN_IDENTITY`,
   `WKS_MACOS_KEYCHAIN` and `WKS_MACOS_NOTARY_PROFILE`, and:
   - signs `wks-shim`, `workspacer` and `wks-tui` in `Contents/MacOS`, then the app, with `--options runtime
     --timestamp --entitlements apps/native/packaging/macos/entitlements.plist`;
   - notarizes a zip of the app (`notarytool submit --wait`), staples the
     ticket to the app and checks it with `spctl --assess --type execute`;
   - builds the `.dmg`, signs it, notarizes and staples it, and checks it
     with `spctl --assess --type open --context context:primary-signature`;
   - writes the `.sha256` after stapling, so it is the checksum of the file
     people download.
   A rejected submission fails the leg and prints Apple's notary log.
4. The smoke step re-checks the mounted `.dmg`: staple tickets, Gatekeeper,
   and `Authority=Developer ID Application` plus the hardened-runtime flag
   on `wks-native`, `wks-shim`, `workspacer` and `wks-tui`.
5. An `always()` step deletes the keychain and any leftover key files.

Each leg submits twice (app, then `.dmg`); Apple usually answers in a few
minutes, and the wait is capped at 45 minutes per submission.

### Entitlements

`apps/native/packaging/macos/entitlements.plist` grants no code-integrity
exceptions: no JIT, no unsigned executable memory, no library-validation or
DYLD exceptions. The app's programs are statically linked Rust, GPUI
draws with Metal, and running PTYs, shells and agent CLIs needs no
entitlement. It does grant `automation.apple-events`, `device.audio-input`
and `device.camera`: macOS attributes those requests from programs the app
runs (an agent calling `osascript`, for example) to the app, and under the
hardened runtime denies them without asking unless the app holds the
entitlement. The Developer ID build's `Info.plist` carries the matching usage
strings for the prompts. The ad-hoc build is unchanged: no hardened runtime,
no entitlements, the same `Info.plist`.

### Running it locally

With a Developer ID identity in your login keychain and a stored profile
(`xcrun notarytool store-credentials my-profile ...`):

```sh
WKS_MACOS_SIGN_IDENTITY="Developer ID Application: Name (TEAMID)" \
WKS_MACOS_NOTARY_PROFILE=my-profile \
  apps/native/scripts/package-macos.sh
```

`WKS_MACOS_SIGN_IDENTITY` alone signs with the hardened runtime without
notarizing.

## Nightlies

Nightlies stay ad hoc, like Windows nightlies stay unsigned. To notarize them
too, drop the `"$NIGHTLY" != "true"` condition in the gate's `macos` step and
update the nightly release notes in `publish-nightly`, which tell macOS users
to run `xattr`.

## Rotating / revoking

Replace the secrets. A revoked Developer ID certificate stops new signatures;
already-notarized builds stay valid unless Apple revokes the ticket. Delete
the App Store Connect API key (or the app-specific password) to stop
notarization.
