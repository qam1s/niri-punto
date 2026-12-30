<h1 align="center">
  <img alt="niri-punto" src="assets/niri-punto.png">
</h1>

<p align="center">
    Keyboard layout corrector for the <a href="https://github.com/niri-wm/niri">niri</a> Wayland compositor
</p>

<p align="center">
    <a href="https://github.com/qam1s/niri-punto/blob/main/LICENSE"><img alt="GitHub License" src="https://img.shields.io/github/license/qam1s/niri-punto?color=blue"></a>
    <a href="https://github.com/qam1s/niri-punto/actions/workflows/build.yml"><img alt="Build" src="https://img.shields.io/github/actions/workflow/status/qam1s/niri-punto/build.yml?branch=main&logo=none"></a>
    <a href="https://crates.io/crates/niri-punto"><img alt="Crates.io Downloads" src="https://img.shields.io/crates/d/niri-punto?color=red"></a>
    <a href="https://github.com/qam1s/niri-punto/actions/workflows/coverage.yml"><img alt="Coverage" src="https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fqam1s%2Fniri-punto%2Fgh-badges%2Fcoverage.json"></a>
</p>

## How it works

The daemon runs as a systemd user service and accesses input devices through a udev uaccess rule. It reads key presses and stores them as scancodes. On your trigger it erases the typed text, switches to the next layout via niri IPC and replays the same scancodes in the new layout. It never grabs the keyboard, so your keyboard keeps working if the daemon dies.

## Install

```sh
cargo install niri-punto && niri-punto setup
```

Or on NixOS with flakes:

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    niri-punto.url = "github:qam1s/niri-punto";
  };

  outputs = { nixpkgs, niri-punto, ... }: {
    nixosConfigurations.host = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        ./configuration.nix
        niri-punto.nixosModules.default
        { services.niri-punto.enable = true; }
      ];
    };
  };
}
```

## Usage

| Trigger      | Subcommand                      | State -> Action                                                                   |
| ------------ | ------------------------------- | --------------------------------------------------------------------------------- |
| Mod          | `convert-word-or-switch-layout` | trailing word -> convert word <br>empty or after Space/Enter/Tab -> switch layout |
| Double Shift | `convert-phrase`                | phrase -> convert phrase                                                          |

You can also bind these actions to your own keys in `~/.config/niri/config.kdl`:

```kdl
binds {
    Mod+A { spawn "niri-punto" "convert-word-or-switch-layout"; }
    Mod+B { spawn "niri-punto" "convert-phrase"; }
}
```

## License

GPL-3.0-or-later [LICENSE](LICENSE).
