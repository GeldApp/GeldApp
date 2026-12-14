# Native startup vault-lock error review

- Reviewed substantive source: `c59a6dc4ade029a3702981211b045d187578852c`. Independent reviewer `gpt-6.1-terra`: **APPROVED**, with no P0, P1 or P2 findings.
- The reported SIGABRT occurred in the synthetic native E2E second-instance vault-lock test. REA evidence `ev_21a9e0e255647441aace314c56fdb71760fc740211e316dbf3fe63615ff385a0` matches the crash UUID to the test binary; the report contains no Objective-C exception reason, so it does not establish an exact cause.
- The change handles a setup lock error with a visible, dismissible error window and a controlled exit. Independent review fixes removed timed error dismissal, corrected the quit exit path, and made the test wait for visible content.
- Local isolated macOS E2E validation covered the visible error, absence of the main workspace, continued operation of the first instance, exit status 1 without a signal, window close and native terminate. Physical biometrics were not tested.
- On the exact reviewed SHA, the required hosted Frontend, Native macOS/Windows, CodeQL, title and commit checks passed at [PR #76](https://github.com/GeldApp/GeldApp/pull/76). Hosted Windows smoke coverage is not physical Windows Hello validation.
- For this documentation record, `fnm exec --using 26.13.1 -- npm run lint` passed with 75 warnings and 5 informational diagnostics, including a Biome schema/CLI version mismatch. The documentation commit is separate from the reviewed substantive SHA.
