# Code signing policy

**Status:** applied for. No release has a Windows signature yet. We applied to SignPath Foundation on 2 January 2027, and this page describes how signing will work once the project is accepted. Until then the installer shows an unknown publisher.

What already protects updates today: every release is signed with BetterRecall's own release key, and the program checks that signature before it installs an update.

## Certificate

To be added when SignPath Foundation has accepted the project: the credit for the signing service and the certificate. Windows will then show SignPath Foundation as the publisher.

## Roles

| Role | Who |
|---|---|
| Authors | [@lnminh1411](https://github.com/lnminh1411) |
| Reviewers | [@lnminh1411](https://github.com/lnminh1411) |
| Approvers | [@lnminh1411](https://github.com/lnminh1411) |

Changes from anyone else are reviewed by a reviewer before they are merged. An approver approves every signing request by hand.

## What is signed

- Only programs built from the source in this repository: the agent, the worker, the user interface, the command line, the MCP server and Setup.
- Releases are built by [GitHub Actions](.github/workflows/release-build.yml) from the public source, with a build attestation.
- Libraries of other projects are shipped as their makers publish them or built from their unchanged source. They are not signed by us. Their licences are in the `LICENSES` folder of the installed app.

## Privacy

See the [privacy policy](PRIVACY.md).

## Report a problem

If a signed file looks wrong, tell us as described in [SECURITY.md](SECURITY.md).
