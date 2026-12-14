# Releasing Tokencup

1. Before the first release, run `pnpm release:key` once in an interactive terminal. Choose a strong password. The default private key is in the home folder under `.tauri/tokencup.key`. You can supply another unused path outside the repository. Commit the public key in `tauri.conf.json`. Keep a second private copy offline. Losing the key prevents future in-app updates. Anyone with the key and password can sign a replacement.
2. Save the private key contents and password as repository secrets named `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Never put them in a command, log or commit.
   Once, for the Gitee mirror: on Gitee open Settings → Private tokens, create a token with only the `projects` permission, and save it as the repository secret `GITEE_TOKEN`. Only the `Mirror` workflow reads it. Without it, releases stay on GitHub alone.
3. For each new version, run `pnpm release:version 0.2.0` with the next version. Add a dated section to both changelogs. Run `pnpm release:check --tag v0.2.0`, commit and merge to main. For the first release use the existing 0.1.0 section.
4. Tag that main commit and push the tag. The workflow tests the code and creates a draft with the Windows x64 installer, its signature, `latest.json` and `SHA256SUMS`. Rerunning replaces draft files only.
5. Download the draft, check the hashes, install it on a test machine and check that Tokencup opens and keeps existing data. Review both languages before choosing **Publish**. Windows may show a SmartScreen warning. The updater key only signs in-app updates.
6. If Actions is unavailable, supply the same two values through the environment on Windows x64, run `pnpm release:build`, and attach the four matching files from `target/release-assets/` to a draft for that tag. Remove the secrets from the environment afterward.

7. Publishing starts the `Mirror` workflow, which copies the release to Gitee. If it fails, rerun the job: it continues where it stopped. By hand, put the token into the environment variable `GITEE_TOKEN` and run `pnpm release:mirror v0.2.0`, or `pnpm release:mirror --local` to use the files in `target/release-assets/`. Behind a proxy also set `NODE_USE_ENV_PROXY=1`. Remove the token from the environment afterward. A Gitee repository holds 1 GB and files up to 100 MB; the script warns from 800 MB. Then delete old installers there, not on GitHub.

Never replace a published tag or its files. Ship a higher version for fixes.

For an unsigned Windows x64 check, run `pnpm release:build --no-bundle`. It uses the same compiler options and scans the executable for local paths without creating an installer or using a signing key. Both build modes respect `CARGO_TARGET_DIR` and fail if the scan finds any matches. The scan reports only the count.
