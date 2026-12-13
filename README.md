<p align="center">
  <img src="docs/readme/header.png" alt="QiTech Framework: direct electronics control from any PC, no PLC required" width="100%">
</p>

<h1 align="center">Next-Gen Machine Software</h1>

<p align="center">
  <a href="https://github.com/qitechgmbh/control/stargazers"><img src="https://img.shields.io/badge/framework%20stars-300%2B-FFB600?style=flat" alt="QiTech Framework stars: 300+"></a>
  <a href="https://www.youtube.com/@qitechde"><img src="https://img.shields.io/badge/youtube%20views-5M%2B-e36209?style=flat" alt="5M+ YouTube views"></a>
  <img src="https://img.shields.io/badge/machines-100%2B%20in%20field-e36209?style=flat" alt="100+ machines in the field">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-LGPL-2da44e?style=flat" alt="License: LGPL"></a>
</p>

<p align="center">
  <b>Realtime up to 80 µs · Free &amp; Open Source · Linux &amp; Rust · Vendor Independent</b>
</p>

<p align="center">
  <a href="#architecture">Architecture</a> ·
  <a href="#use-cases">Use cases</a> ·
  <a href="#qitech-core-repo-overview-quick-start-tui">QiTech Core Repo Overview</a> ·
  <a href="https://github.com/qitechgmbh/qitech_framework/wiki">Wiki Core</a>
</p>

<table>
  <tr>
    <td width="50%" valign="top">
      <a href="https://youtu.be/r_BWuO5jOdU"><img src="docs/readme/video-wago-overview.jpg" alt="Overview: software and company"></a><br>
      <b><a href="https://youtu.be/r_BWuO5jOdU">Overview: software and company</a></b><br>
      <sub>Framework explainer and use cases, with WAGO</sub>
    </td>
    <td width="50%" valign="top">
      <a href="https://youtu.be/cj_RBrrf20A"><img src="docs/readme/video-pilz-safety.jpg" alt="Overview: safety and testing"></a><br>
      <b><a href="https://youtu.be/cj_RBrrf20A">Overview: safety and testing</a></b><br>
      <sub>Full line demo and machine safety, with PILZ</sub>
    </td>
  </tr>
</table>

## Architecture

<p align="center">
  <img src="docs/readme/architecture.png" alt="QiTech Framework architecture: qitech_control, qitech_core and qitech_lib, two use cases, on top of I/O modules from any vendor" width="100%">
</p>

Our framework is modular. This repo, QiTech Core (legacy name: `qitech_framework`), is the machine runtime in the middle: machine lifecycle, EtherCAT and Modbus binding, schemas and properties, the TUI and the Hub session layer. It builds on the drivers of [`qitech_lib`](https://github.com/qitechgmbh/qitech_lib). Our own [QiTech machines](https://www.youtube.com/watch?v=-oit9mrCWc4) run [`qitech_control`](https://github.com/qitechgmbh/control). You can clone this or give it to your agents as a reference.

**Use case A: Clone everything**<br>
For your machines, put your UI and business logic in your own repo, for example `companyxy_control`, on top of [`qitech_core`](https://github.com/qitechgmbh/qitech_framework) (legacy name: `qitech_framework`). Start here for use case A.

**Use case B: Drivers only**<br>
Use only [`qitech_lib`](https://github.com/qitechgmbh/qitech_lib) for direct electronics control, as a drop-in replacement for your PLC.

<table>
  <tr>
    <td width="50%" valign="top">
            <a href="https://youtu.be/KwC9g2Vn_Lc"><img src="docs/readme/video-library-explainer.jpg" alt="QiTech Library explained"></a><br>
      <b><a href="https://youtu.be/KwC9g2Vn_Lc">QiTech Library explained</a></b><br>
      <sub>Open source EtherCAT from a mini PC to WAGO, Beckhoff, PILZ</sub>
    </td>
    <td width="50%" valign="top">
      <a href="https://youtu.be/J2gglHAIqac"><img src="docs/readme/video-why-ethercat.jpg" alt="Why EtherCAT?"></a><br>
      <b><a href="https://youtu.be/J2gglHAIqac">Why EtherCAT?</a></b><br>
      <sub>Fieldbus basics, protocol comparison, Rust in practice</sub>
    </td>
  </tr>
</table>

---

## Use cases

<table>
  <tr>
    <td width="50%" valign="top">
      <a href="https://www.youtube.com/watch?v=qS72euexgFE"><img src="docs/readme/usecase-bottlecap-sorter.jpg" alt="AI image recognition + automation"></a><br>
      <b><a href="https://www.youtube.com/watch?v=qS72euexgFE">AI image recognition + automation</a></b><br>
      <sub>Camera, AI model and EtherCAT I/O in one machine</sub>
    </td>
    <td width="50%" valign="top">
      <a href="https://www.youtube.com/watch?v=-oit9mrCWc4"><img src="docs/readme/usecase-filament-line.jpg" alt="Full QiTech extrusion line"></a><br>
      <b><a href="https://www.youtube.com/watch?v=-oit9mrCWc4">Full QiTech extrusion line</a></b><br>
      <sub>Extruder, cooling, laser and winder in one UI</sub>
    </td>
  </tr>
</table>

---

## QiTech Core repo: Overview, Quick start, TUI

Clone it, or give it to your agents as a reference. The crates in this repo are still named `qitech_framework_*`.

### How it works

A machine has four parts:

1. A **schema** (YAML) declares its identity and its resources: config properties, state, measurements, commands and events.
2. A **struct** holds hardware handles, resource handles and internal state.
3. **`build`** runs once at startup. It finds the hardware and creates the resources.
4. **`act`** runs every cycle. This is your control logic.

The **Runtime** runs the machines. It discovers the hardware (EtherCAT, Modbus RTU, XTREM), builds one instance per machine it finds, and calls `act` in a tight loop. A **controller** connects to the Runtime to watch and operate the machines: the built-in [TUI](#tui), the [Hub](#hub) for your own APIs and databases, or your own implementation.

Machine execution never waits for data delivery. Reports are ordered and never dropped, and the Runtime stops cleanly instead of running on with an incomplete history. Details in [Protocol](https://github.com/qitechgmbh/qitech_framework/wiki/Protocol).

| Crate | What it does |
|---|---|
| `qitech_framework` | Runtime, machine traits, `BuildContext`, `run_with_tui` and `run_with_hub` |
| `qitech_framework_core` | Schemas, protocol, sessions, reports and requests, quantities and vendors |
| `qitech_framework_macros` | `#[derive(Machine)]` and `#[machine_build]`, which load and check your schema at compile time |
| `qitech_framework_tui` | Terminal UI for running and testing machines |
| `qitech_framework_hub` | Async controller framework for your own integrations: listeners and actors |

### Quick start

Step-by-step guides are in the wiki: [Minimal Example: Digital Output](https://github.com/qitechgmbh/qitech_framework/wiki/Minimal-Example-Digital-Output-Video-Script) builds a complete machine that switches the four outputs of a Beckhoff EL2004 from the TUI, and [Creating a Machine](https://github.com/qitechgmbh/qitech_framework/wiki/Creating-a-Machine) shows how to use the framework in your own project.

### TUI

`run_with_tui` starts the Runtime and a full terminal UI in one process. See every machine's values live, change config, run commands, chart measurements and follow every request. Made for development and commissioning, over SSH too.

<table>
  <tr>
    <th width="33%">Config</th>
    <th width="33%">Edit with constraints</th>
    <th width="33%">History of a property</th>
  </tr>
  <tr>
    <td><img src="docs/readme/fw-tui-config.png" alt="TUI: config properties"></td>
    <td><img src="docs/readme/fw-tui-edit.png" alt="TUI: editing a config value"></td>
    <td><img src="docs/readme/fw-tui-history.png" alt="TUI: history of a config property"></td>
  </tr>
  <tr>
    <th width="33%">Commands</th>
    <th width="33%">Chart</th>
    <th width="33%">Transactions</th>
  </tr>
  <tr>
    <td><img src="docs/readme/fw-tui-commands.png" alt="TUI: commands"></td>
    <td><img src="docs/readme/fw-tui-chart.png" alt="TUI: live chart of a measurement"></td>
    <td><img src="docs/readme/fw-tui-transactions.png" alt="TUI: every request with its result"></td>
  </tr>
</table>

Keys: `↑` `↓` move, `←` `→` switch tabs, `Enter` edit or run, `Space` history or chart, `+` `-` zoom, `Esc` back, `q` quit. Full reference in [TUI](https://github.com/qitechgmbh/qitech_framework/wiki/TUI).

<table>
  <tr>
    <td width="50%" valign="top">
      <a href="https://www.youtube.com/watch?v=kMM4A4GWYBw&amp;t=724s"><img src="docs/readme/video-tui.jpg" alt="QiTech Core TUI in our first industrial project"></a><br>
      <b><a href="https://www.youtube.com/watch?v=kMM4A4GWYBw&amp;t=724s">TUI in our first industrial project</a></b><br>
      <sub>Testing EtherCAT terminals and commissioning from the terminal (from 12:04)</sub>
    </td>
    <td width="50%" valign="top">
      <img src="docs/readme/video-coming-soon.jpg" alt="Coming soon"><br>
      <b>Coming soon</b><br>
      <sub>Next video on QiTech Core</sub>
    </td>
  </tr>
</table>

### Hub

For production, the Hub (`qitech_framework_hub`) holds the session with the Runtime and fans the data out to your own code. **Listeners** receive schemas, init events and reports. **Actors** run as their own tasks and can send requests back, for example your own API or an automation script.

```rust
let config_hub = HubConfiguration::new()
    .listener(MyListener::new())
    .actor(MyApi::new());

run_with_hub(config_rt, config_hub).await.unwrap();
```

Details in [Hub](https://github.com/qitechgmbh/qitech_framework/wiki/Hub).

### Examples

Run an example with `cargo run -p <package>`.

| Package | Hardware | Shows |
|---|---|---|
| `beckhoff_el2004` | Beckhoff EL2004, EtherCAT digital output | the minimal machine: config properties with change callbacks |
| `beckhoff_el2001` | Beckhoff EL1002, digital input | reading inputs into state |
| `beckhoff_el3021`, `beckhoff_el4008` | Beckhoff analog input and output | analog values with units |
| `wago_750_402`, `wago_750_455`, `wago_750_531`, `wago_750_554` | WAGO 750 modules behind a 750-354 coupler | the same machine pattern on WAGO hardware |
| `qitech_laser` | QiTech laser diameter sensor, Modbus RTU | units, state, measurements, events, hardware fault handling |
| `xtrem_scale` | GRAM XTREM scales, UDP | commands, several instances of one machine type |

All supported terminals and devices are listed in [`qitech_lib`](https://github.com/qitechgmbh/qitech_lib#supported-hardware).

## Documentation

**[Full QiTech Core documentation in our wiki](https://github.com/qitechgmbh/qitech_framework/wiki)**<br>
Guides (Creating a Machine, minimal examples for Beckhoff and WAGO), concepts (Resources, Quantities and Units, Vendors, Journals, Reports, Subscriptions, Protocol) and the TUI and Hub controllers.

## Contributing

Issues and pull requests are welcome. New example machine, better docs, a bug from your setup: all of it counts. Questions or ideas? [Open an issue](https://github.com/qitechgmbh/qitech_framework/issues).

## Paid add-on modules

<table>
  <tr>
    <th width="50%">CRA: Cyber Resilience Act</th>
    <th width="50%">Functional Safety</th>
  </tr>
  <tr>
    <td valign="top">
      We are building paid CRA services: compliance work for machine builders who run QiTech.<br><br>
      We are also working on TÜV-verified, compliant update modules with public key infrastructure, admin roles and 2FA for all machines. This matters most if you ship many machines into the EU.
    </td>
    <td valign="top">
      QiTech Framework does not run safety logic. Safety comes from autonomous safety modules from WAGO or Beckhoff, or from external PILZ safety PLCs.<br><br>
      We are building <code>qitech_safety_lib</code>: drivers and diagnostics for all safety modules. It will be source-available under a commercial license.
    </td>
  </tr>
</table>

## License

LGPL, whole repo. Use it in commercial machines, keep your machine code closed if you want, share changes to the library. Details in [LICENSE](LICENSE).

---

<p align="center">
  <a href="https://www.qitech.de">qitech.de</a> ·
  <a href="https://www.youtube.com/@qitechde">QiTech YouTube</a> ·
  <!-- TODO: add the link of the QiTech Software YouTube channel -->
  <a href="#">QiTech Software YouTube</a>
</p>

<p align="center"><sub>Made with ❤️ by QiTech in Darmstadt, Germany</sub></p>
