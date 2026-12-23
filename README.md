<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/splash.svg">
    <img src="assets/logo-light.svg" alt="PengVIn" width="460">
  </picture>
</p>

<h1 align="center">PengVIn AMD</h1>

<p align="center">
  An unofficial fork of PengVIn tuned for AMD cards on Linux<br>
  <a href="#português">Leia em português</a>
</p>

This is [PengVIn](https://radicle.network/nodes/iris.radicle.network/rad:z2K8fticzSEZb5PF9YDFk2GHY3V3b) with CPU, memory and stutter work measured on an RX 7600. It is not made or supported by PengVIn's authors: report problems with this version here, not to them.

It contains no game files and does not help you get them. You need your own dump of a game you own.

## Requirements

- Linux on x86-64. Windows is not supported.
- A CPU with AVX2.
- An AMD RDNA 2, 3 or 4 card. This fork was only tested on RDNA 3 (RX 7600).
- 16 GB of RAM, and about 30 GB of free disk space for the build.

## Install

1. Install the build tools.

Arch, CachyOS, Manjaro:

```sh
sudo pacman -S --needed base-devel git rustup python glslang ninja unzip 7zip libxcb libx11 libxshmfence libxrandr wayland
```

Fedora, Nobara:

```sh
sudo dnf install gcc gcc-c++ make git python3 glslang ninja-build flex bison unzip pkgconf-pkg-config libxcb-devel libX11-devel libxshmfence-devel libXrandr-devel wayland-devel
```

Debian, Ubuntu, Mint:

```sh
sudo apt install gcc g++ make git python3 python3-venv glslang-tools ninja-build flex bison unzip pkg-config libxcb1-dev libxcb-randr0-dev libx11-xcb-dev libxcb-dri3-dev libxcb-present-dev libxcb-shm0-dev libxcb-sync-dev libxcb-xfixes0-dev libxshmfence-dev libxrandr-dev libwayland-dev
```

SteamOS, Bazzite and other immutable systems: install [Distrobox](https://distrobox.it); the installer makes a box of its own and installs the tools there.

On distributions without a `rustup` package, install it from [rustup.rs](https://rustup.rs). You do not need Radicle.

2. Download and install PengVIn AMD. It builds from source for your own CPU, so it takes a while.

```sh
git clone https://github.com/bulletforce885-commits/pengvin-amd.git
./pengvin-amd/install.sh
```

3. It opens by itself and stays in your application menu as **PengVIn AMD**. In the launcher, choose your game folder (the one with `game_scarlett_master.exe` and `shaders.rpf`) and let Setup build the graphics driver it asks for. The driver is Mesa with PengVIn's patch; it is kept in PengVIn's folder and does not replace your system's.

The game folder can be on any drive, including a Windows partition, as long as Linux has it mounted before you press Play. The path is yours to choose: nothing in this repository points to one.

The optimizations that replace game routines check the game's code first. On a game version they do not know, they stay off and the game's own routines run.

Updates come from this repository, through the launcher or by running `install.sh` again.

**If you already have the original PengVIn:** this takes its place and uses the same settings and saves. Back up `~/.config/PengVIn` and `~/.local/share/PengVIn` first. To go back, run the original's own installer.

## What is different

These are on by default. Add `=0` to turn one off, or use `PENGVIN_AMD_DEFAULTS=0` to turn all of them off:

```sh
PENGVIN_AMD_DEFAULTS=0 ~/.local/share/PengVIn/current/pengvin gui
```

| Switches | What they do |
|---|---|
| `PENGVIN_STOCK_CALM`, `STOCK_GATHER`, `STOCK_WHOLE`, `STOCK_COLLAPSE`, `PREGROW_RAM` | Prepare GPU memory blocks at load and in calm moments, so driving into a busy area does not stall. Uses about 512 MB more RAM, so it stays off below 12 GB. |
| `PENGVIN_DRAIN_LATE`, `REREAD_SPARSE`, `TABLE_LANES`, `VIEW_GENS`, `SLOTMAP_PREFETCH`, `NATIVE_TABLES` | Copy and reread the game's descriptor tables with less work. |
| `PENGVIN_JOB_WAKE_MAX`, `FWPOOL_PEEK`, `AHEAD` | Wake fewer simulation workers and take fewer locks. The worker limit applies only to CPUs with fewer than 14 threads. |
| `PENGVIN_NATIVE_MIXER`, `OPUS_C` | Faster audio mixing and decoding. Uses the system's `libopus` when it is there. |
| `PENGVIN_ONE_KEEP`, `STAGING_CARD`, `QUEUE_SCRATCH` | Fewer duplicate copies and allocations. |
| `PENGVIN_FENCE_OPEN` | Waits for unfinished GPU work before reusing memory. |
| `PENGVIN_FULL_REFLECTIONS` | Reflections at full resolution. This one looks better but costs some FPS. |

On an RX 7600, Ryzen 5 5500 and 16 GB of RAM, our own build averages about 42 FPS with a 1% low near 30 in the built-in Rush Hour benchmark, with settings close to [`config/rx7600.toml`](config/rx7600.toml). That machine also uses a profile-guided build, a `sched_ext` scheduler and `mitigations=off`, none of which the installer sets up, so expect somewhat less.

## Known problems

- **GPU hangs:** on the RX 7600 we saw a few `ring gfx_0` or `ring comp_1` timeouts, which close the game. The cause is not known. If it happens to you, try `PENGVIN_PREGROW_RAM=0`, then `PENGVIN_AMD_DEFAULTS=0`, and open an issue with your card, kernel version and log.
- Other AMD cards, and distributions other than CachyOS, have not been tested with this fork.

## Português

Este é um fork não oficial do PengVIn, com otimizações de CPU, memória e travadas medidas numa RX 7600. Os autores do PengVIn não dão suporte a esta versão: relate os problemas aqui.

Ele não contém arquivos do jogo nem ajuda a consegui-los. Você precisa da sua própria cópia, extraída de um jogo que você tem.

**Requisitos:** Linux x86-64, processador com AVX2, placa AMD RDNA 2, 3 ou 4 (testado só em RDNA 3), 16 GB de RAM e cerca de 30 GB livres. Não funciona no Windows.

**1. Instale as ferramentas de compilação** com o comando da sua distribuição, na seção [Install](#install). No SteamOS e no Bazzite, instale só o [Distrobox](https://distrobox.it). Não precisa do Radicle.

**2. Baixe e instale.** A compilação demora:

```sh
git clone https://github.com/bulletforce885-commits/pengvin-amd.git
./pengvin-amd/install.sh
```

**3. Abra o PengVIn AMD** no menu de aplicativos, escolha a pasta do jogo e deixe o Setup compilar o driver que ele pedir. O driver do seu sistema não é alterado.

A pasta do jogo pode ficar em qualquer disco, inclusive numa partição do Windows, desde que ela esteja montada no Linux antes de jogar.

As otimizações já vêm ligadas e se ajustam ao computador: a reserva de memória só liga com 12 GB de RAM ou mais, e as trocas de rotinas só acontecem na versão do jogo que elas conhecem. Para desligar todas, abra com `PENGVIN_AMD_DEFAULTS=0`. As atualizações vêm deste repositório.

**Se você já usa o PengVIn original:** esta versão toma o lugar dele e usa as mesmas configurações e saves. Antes, faça cópia de `~/.config/PengVIn` e `~/.local/share/PengVIn`.

**Se a placa travar** e o jogo fechar (`ring ... timeout`), tente `PENGVIN_PREGROW_RAM=0` e depois `PENGVIN_AMD_DEFAULTS=0`, e abra uma issue com a placa, a versão do kernel e o log.

## License

GPL-3.0, like PengVIn. See [LICENSE](LICENSE) and [THIRD-PARTY.md](THIRD-PARTY.md).

## DLSSNR-AMD

PengVIn can run DLSSNR-AMD neural rendering on an AMD RDNA 4 GPU with RADV. It runs on the SDR scene after upscaling, before the title's separate UI and the PengVIn overlay are blended. Use SDR output and leave frame generation off. The first activation builds the network in the background.

Install it with your own `nvngx_dlssnr.dll` (310.9.16 or 310.8.0), or a ZIP containing that DLL. Setup builds the native Vulkan adapter, verifies the release files, and extracts the model weights without loading the DLL. It needs a C++ compiler, Vulkan headers and loader development files, and Python 3.

```sh
pengvin setup --dlssnr-model /path/to/nvngx_dlssnr.dll
pengvin run --set display.neural_rendering=true
```

The 310.9.16 DLL supplies the faster `CC_SMALL_FP8` model. PengVIn uses `CC_SILVER_AARDWOLD` when only the 310.8.0 model is installed. See the [DLSSNR-AMD release](https://gitlab.com/mochizuki0323/DLSSNR-AMD/-/releases/v0.1.1-alpha-hotfix) for model and driver details.

## Credits

PengVIn is the work of these people; this fork builds on it.

- 2SHY
- AnitaNothahit
- Arisechikun
- Boobaloo
- Cadyx
- cbd
- cerealfordinner
- Class
- ClosetPie
- Communist Austin Ayers
- d@wgson
- Dazd
- deadkid14
- Dot
- ę
- eryk (larp)
- Exo
- FLOPPY
- Florens
- Freaknd
- Fufunatorious
- goldfishdev
- Hellbound
- HeroOfOlympus
- Hufflez
- igotinfected
- Keldix
- Kroete
- ligmaballs
- lobomfz
- LOCKhart
- luke was here :)
- Noranumi
- owlw
- P@bc
- post
- Raptorbk45
- Rollins
- sandhu-s
- Semog
- SenNerd
- Smimo
- tav5c
- umceko
- v.v
- Valak
- VC12
- volcie
- zocram

## Extra credits

my beautiful wife