# JavaFX Reference Documentation (historical)

> **Historical reference — the replaced JavaFX UI.** Every document in this
> directory describes the original Kotlin/JavaFX implementation
> (`isma-ui-javafx`), which the Rust port in this repository replaced. They
> are kept as the **behavioral/UX parity spec** for the port — what the UI
> must do — and **not** as a description of the current architecture: the
> JavaFX module layout, Koin DI, Gradle build, and environment-variable
> names (`ISMA_COMPILER_CLI`, `ISMA_GRIN_SCRIPT`, …) they describe no longer
> exist. File references like `app/src/main/kotlin/...` point into the
> `isma-ui-javafx` reference repo, which is not vendored here.
>
> For the current Rust architecture see [the docs hub](../README.md) and
> [AGENTS.md](../../AGENTS.md); per-feature status and recorded deviations
> live in [parity-checklist.md](../parity-checklist.md).

## Index

| Document | Description |
| --- | --- |
| [Architecture](01-architecture.md) | Design principles, module structure, dependency graph, startup flow |
| [Domain Layer](02-domain-layer.md) | Domain models, interfaces, result streaming |
| [External Services](03-external-services.md) | CLI process layer, compiler/runner adapters, facade, LSP client |
| [UI Components](ui-components/README.md) | App module structure, DI, services, views, editors |
| [Build & Deployment](04-build-and-deployment.md) | Gradle config, modules, dependencies, startup |
| [UX Reference](05-ux-reference.md) | Complete user experience specification: windows, menus, dialogs, transitions, features |
| [Blueprint Editor](blueprint-editor/README.md) | MVVM architecture, algorithms, UX spec |
| [Use Cases](use-cases/README.md) | End-to-end user flows |

The UX Reference and the use cases are the most durable parts: the Rust port
tracks them for feature parity (see [parity-checklist.md](../parity-checklist.md)).