# Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org).

## What is signed

- The portable `instant-gallery.exe` attached to each [GitHub release](https://github.com/sparsh-kamat/instant-gallery/releases), and the same exe inside the release zip.
- The Microsoft Store version is signed by Microsoft when it is published, not with this certificate.

Every signed file is built from this repository's source by the [Release workflow](.github/workflows/release.yml) on GitHub-hosted runners. Nothing built on a personal computer is signed. SignPath checks that each file it signs came from that workflow, and a maintainer approves every signing request by hand.

## Team roles

| Role | Members |
| --- | --- |
| Committers and reviewers | [sparsh-kamat](https://github.com/sparsh-kamat) |
| Approvers | [sparsh-kamat](https://github.com/sparsh-kamat) |

Changes from anyone else, including pull requests, are reviewed by a committer before they are merged. All team members use multi-factor authentication for GitHub and SignPath.

## Privacy

This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it. See the [privacy policy](PRIVACY.md) for the details.

## Reporting a problem

If you think a signed file is malicious or was not built from this repository, please report it as described in [SECURITY.md](SECURITY.md).
