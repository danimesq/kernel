# Repository Guidance

## Kernel ownership

This repository contains the Redox kernel. Keep kernel-space mechanisms and interfaces here, including architecture support, memory management, interrupt handling, scheduling, and system calls.

Redox userspace device drivers and their shared userspace driver libraries belong to `redox-os/base`, under its `drivers/` directory. That directory is not a standalone repository. The former standalone `redox-os/drivers` repository is archived; do not treat it as the current driver source tree.

## Choosing the correct repository

- Change kernel mechanisms, kernel APIs, architecture bring-up, or kernel-side hardware support here.
- Change userspace device drivers, driver daemons, and userspace driver libraries in `redox-os/base/drivers/`.
- Change build recipes, packages, and operating-system integration in `redox-os/redox`.

A hardware topic alone does not determine repository ownership. Decide based on whether the code executes as kernel-space functionality or as a userspace component, and inspect its existing integration before editing.

Prefer current source trees and build recipes over stale search results, archived repositories, or historical documentation.
