# AI and agent features

Research as of 29 December 2026. **Built:** a read-only MCP server (part of 1),
the injection tripwire (15) and the redacted, size-limited context that any
advice would receive; drift triage (5) is in `drift`, without reading the audit
log. Nothing calls a model. The other features are not built in this tree;
`explain` quotes recorded and cluster evidence without a model, which is a base
for 2.

## What ships today
- **Argo CD**: no built-in AI found. The argoproj-labs [MCP server](https://github.com/argoproj-labs/mcp-for-argocd) has app, resource, event, log, sync, delete and action tools, with an opt-in read-only mode (writes are on by default).
- **Akuity**: [On-Call Agent](https://docs.akuity.io/intelligence/akuity-agents/on-call-agent) follows runbooks, can commit to a branch or `main`, or open a PR. [Agentic Control Plane](https://akuity.io/blog/agentic-control-plane-mcp-server) (Sep 2026) adds MCP with per-user identity and approvals.
- **Flux Operator**: [MCP server](https://fluxoperator.dev/mcp-server/) with root cause, environment comparison, diagrams, secret masking, read-only mode, impersonation, and audit/debug skills.
- **Harness**: [MCP server](https://developer.harness.io/docs/platform/harness-ai/connect-with-ai/harness-mcp-server/) including GitOps; AI [verification and rollback](https://www.harness.io/blog/q2-2026-product-update-harness-continuous-delivery-gitops).
- **Octopus/Codefresh**: [AI assistant, MCP](https://octopus.com/docs/octopus-ai), [agent governance](https://octopus.com/blog/agent-governance).
- **GitLab**: [pipeline fix flow](https://docs.gitlab.com/ci/pipelines/fix_pipeline/), MCP server ([maturity reports conflict](https://agentry.news/agent/gitlab-194-adds-mcp-server-tools-to-duo-agent-platform)). No GitOps-specific troubleshooting found.
- **k8sgpt**: analysis and MCP; an [open PR](https://github.com/k8sgpt-ai/k8sgpt-operator/pull/896) (26 Dec) adds propose/approve remediation, approval bound to the change hash, verify and roll back.
- **KubeVirt**: [containers/kubernetes-mcp-server](https://github.com/containers/kubernetes-mcp-server) has VM lifecycle and troubleshoot tools; a [guest console MCP](https://github.com/codingben/kubevirt-console-mcp) exists.

## Complaints AI could help with
- [2026 Argo survey, via secondary report](https://thestackobserver.com/gitops-grows-up-what-the-2026-argo-cd-survey-and-fluxs-10th-birthday-reveal-about-the-state-of-deployment-automation/): scaling 34%, RBAC 24%, troubleshooting 23%, promotion 21% (original blog returned 403).
- Perpetual or unexplained OutOfSync ([guide](https://kloudvin.com/learn/argocd-zero-to-hero/argocd-diffing-drift-ignoredifferences/), anecdotal).
- VMs: [stopped VM reported Suspended, sync never ends](https://github.com/argoproj/argo-cd/issues/29663); [RestartRequired stuck from defaulted fields](https://github.com/kubevirt/kubevirt/issues/17610).

## Known risks
- [LogJack](https://arxiv.org/abs/2604.15368): injected cloud logs got commands run verbatim 0% to 86% by model; cloud guardrails caught at most 1 of 32.
- [AIOpsDoom](https://arxiv.org/abs/2508.06394): attackers craft telemetry that steers remediation agents.
- [argocd-mcp unauthenticated control](https://aistackcurrent.com/news/argocd-mcp-unauthenticated-control-cve-2026-82456/) (CVE-2026-82456, reported fixed in 0.9.0).
- [Argo secret masking skipped](https://cve.now/CVE-2026-159567) on malformed last-applied annotation (aggregator only).
- [OWASP Agentic Top 10](https://genai.owasp.org/): goal hijack, tool misuse, privilege abuse.

## Rules for every feature
The model gets redacted, size-limited data, labelled untrusted. It has no cluster or Git write credential and cannot approve. Output is schema-checked text, a typed request from a fixed set, or a patch for a PR; never a command. Redaction fails closed. Every change becomes a plan a human approves by digest. Any model (local included); core works with none. Egress is explicit and logged.

## What is built

- **1, in part.** `zyvor-dhruva mcp`: status, history, plan and explanations over
  standard input and output, with the caller's own credentials. It has no tool
  that changes anything and returns no digest. Not built: a networked server with
  its own sign-in of each user.
- **15.** `advice::tripwire` flags instruction-like phrases and invisible
  characters. A fixed phrase list in English: advisory, and easy to get around.
- **Context for advice.** `advice::Bundle`, used by every MCP answer. Redaction
  is by known Secret values and by the shape of credentials, so it cannot be
  complete; that is why values are never included and cluster messages are off
  unless asked for. Not built: feature 16, a record of what a model saw.

## Features
"Have it": Yes, Part, or NF (not found in this limited search, not proof of absence). Sizes are estimates.

| # | Feature: what it does | Data | Safety rule (extra) | Size | Have it |
|---|---|---|---|---|---|
|1|**MCP server**: query, diff, create plan|API, plans|Authenticated per user; no approve tool|M|Yes: Argo, Flux, Akuity|
|2|**Failure explanation** citing evidence|Job log, events, conditions|Quote sources; "unknown" allowed|M|Yes: many|
|3|**Plan risk review**: deletes, downtime, privilege|Three-way diff|Rules set the floor; model only adds warnings|M|NF for model-based|
|4|**Plain-language plan summary**|Diff|Raw diff and deletions always shown|S|Part|
|5|**Drift triage**: who changed what, adopt or revert|managedFields, audit log, Git|Never auto-ignore fields|M|Part: Flux, Argo diff tools|
|6|**Noise-rule suggestions** for defaulted fields|Repeated diffs, schema|Rule is a reviewed PR with test|S|NF|
|7|**Rollback advice**: target and what will not revert|History, health, inventory|Warns on data/schema; rollback is a new plan|M|Part: Harness, k8sgpt PR|
|8|**Agent-proposed PRs** to fix failures|Git, evidence|Branch only; no self-merge; protected paths|M|Yes: Akuity, GitLab|
|9|**Natural-language queries** across apps, VMs|Inventory index|Compiles to visible read-only query, user's RBAC|M|Part: MCP chat|
|10|**Change timeline** correlating incidents with commits|History, events|Correlation labelled as such|M|Part: Akuity, Flux|
|11|**Runbooks**: human-written, model picks|Runbooks in Git|Typed steps, each planned|L|Yes: Akuity|
|12|**Promotion advisor** between environments|Both states, history|Promotion is a PR|M|Yes: Akuity|
|13|**Environment comparison**, intended vs accidental|Rendered manifests|Read only|S|Yes: Flux|
|14|**Repo audit** and policy drafting|Git|Policies run in audit mode first|M|Yes: Flux skills; OctoDoctor (no LLM)|
|15|**Injection tripwire**: flags instruction-like text in logs, manifests|Model inputs|Advisory only, not the defence|S|Part: Octopus screens|
|16|**"What the model saw"** record bound to the advice|Prompt, model ID|Redacted, access controlled|S|Part: Octopus transcripts|
|17|**Agent identity, budgets, kill switch**|Config, audit|Rate and scope caps|M|Part: Octopus, Akuity|
|18|**Fleet failure grouping**, one cause|Multi-cluster status|Tenant isolation|M|NF|
|19|**Post-deployment verification** from metrics|Metrics, baseline|May recommend, not roll back|M|Yes: Harness|
|20|**Dependency/impact map**|Owner and reference graph|Built by code, model narrates|M|Part: Flux|
|21|**Upgrade advisor**: removed APIs, CRD changes|Schemas, release notes|Deterministic check first; notes untrusted|M|NF|
|22|**Stuck-operation doctor**: finalizers, hooks, Jobs|Job, object status|Never strips finalizers itself|S|Part|
|23|**Incident report draft**|Timeline|Human publishes|S|Part|
|24|**VM change impact**: live, restart or migrate|VM, VMI, KubeVirt config|From KubeVirt rules; show "uncertain"|L|NF|
|25|**VM health doctor**: stopped on purpose vs broken; RestartRequired cause|runStrategy, conditions|Deterministic first|M|Part: k8s MCP|
|26|**Migration readiness** and failure explanation|VMI conditions, PVC modes, nodes|Migrate only via approved plan|M|Part: troubleshoot tools|
|27|**Data-loss review** for disks|DataVolumes, PVCs, snapshots, reclaim policy|Never proposes prune of data; typed confirmation|M|NF|
|28|**Snapshot-before-change** proposal|Snapshot classes, guest agent|Snapshot is a plan step; say if not app-consistent|M|NF|
|29|**Guest console diagnosis** (panic, boot loop)|Screenshot, serial log|Opt-in per VM; may hold secrets; local model default; no input|L|Part: community tools|
|30|**VM import assistant** (live VM to Git)|Live VM|Strip defaults and secrets; PR; adoption plan|M|NF|
|31|**Capacity and placement check** before start or drain|Nodes, instancetypes, devices|Estimate, not guarantee|M|NF|
|32|**cloud-init and VM spec linter**|Userdata, spec|Secrets masked before model|S|NF|

## Suggested order
1. Deterministic base: VM health (25), VM impact (24), data-loss review (27), query API.
2. Read-only AI: 2, 3, 1, 5, 4.
3. Proposals: 8, 7, 28.

## Design notes
- The digest should cover live object versions, and VM actions (restart, migrate, snapshot) should be typed plan steps.
- Digest-bound approval alone is no longer unique (k8sgpt PR). VM awareness inside the plan is the more likely differentiator.

## Not verified
Versions, dates and maturity of Harness, Octopus and GitLab features; CVE records against NVD; whether the Argo VM health fix merged (issue is closed); KubeCon announcements. Vendor claims were not tested.
