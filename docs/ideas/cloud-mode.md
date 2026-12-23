# Cloud mode: Writer-run hosting

Status: **parked** (2026-12-22). Not planned, no ADR.

## Shape

Writer hosts a user's vault and agent host for them, runs the Matrix bot and the Docker containers, and keeps them updated. The user's desktop connects to a Writer-managed instance instead of a Docker host they run themselves. Accounts, billing and a control plane run by the project sit between the user and the instances.

What is decided now (in design, not yet built) is self-hosted only: the Docker image, `writer serve`, desktop-driven setup and the Matrix gateway in [SPECs/server-mode-spec.md](../../SPECs/server-mode-spec.md), decided in [ADR 2026-12-22](../../docs/decisions/2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md). None of that assumes, or is blocked on, this idea.

Why the maintainer parked it (2026-12-22): the self-host path has to exist and be used first, and cloud hosting multiplies the open questions below rather than removing any of them. A hosted mode is only worth reconsidering when self-hosted server mode has been in use and one of these is true: users cannot or will not run a Docker host, or the setup/operations cost is the main reason server mode is unused.

## What must be answered before this becomes a spec

1. **Who owns the credentials and the host?** Writer would hold users' agent logins (Claude OAuth tokens, OpenCode auth exports), Git tokens and Matrix bot sessions on its own infrastructure. Who can access them, how are they rotated/revoked when a subscription ends, and what is the breach blast radius (each host is remote code execution by design)?
2. **Tenancy and isolation.** One container per user, one host per user, or shared processes? How are vaults, Matrix stores, host secrets, agent processes, Docker volumes and the control plane isolated? What stops one tenant's agent or a host escape from reaching another's data?
3. **Who can reach a host and how?** The control channel is desktop-outbound to a host the user owns today. In cloud mode Writer's control plane would route clients to instances; authentication, device pairing, revocation and abuse of the relay all need a design.
4. **Data residency and compliance.** Where are vaults, chat notes, Matrix room keys, backups and logs stored? Which jurisdictions/users are supported, what retention is offered, and who is the data processor?
5. **Billing and payment.** Metering agent usage and storage, plans, trials, failure/lockout behaviour when payment fails, refunds and tax. Nothing about billing exists in Writer today.
6. **Abuse and content rules.** Hosted agents produce and run code and join Matrix homeservers. What limits, reporting, suspension and terms are needed; who is liable for what a hosted instance does?
7. **Operations.** Provisioning, upgrades, backups/restore, disaster recovery, support access, SLOs, incident handling and status communication for other people's machines. Self-hosted users run their own upgrades and backups.
8. **Why self-hosted is insufficient.** Concrete evidence that users cannot run Docker or a small server, and that a cloud mode is needed rather than better setup, remote Docker contexts or a managed-home-server recipe (which is a smaller self-host feature).

Until those are answered, hosted cloud mode stays parked and self-hosted server mode is the only "cloud" shape Writer builds.
