# Choc

Barra de tarefas para Windows 11, nativa (Rust + [Slint](https://slint.dev)), com o visual Gel do Novorizontino.

## Instalar

Baixe o instalador em [Releases](https://github.com/Novorizontino/choc/releases/latest). Ele instala só para o seu usuário, em `%LOCALAPPDATA%\Choc\choc.exe`. O app se atualiza sozinho pelos releases deste repositório. Quem tem a versão web (0.1.x) recebe a nativa pela atualização normal: o instalador substitui a versão web na mesma pasta.

## Rodar

Precisa do Rust (MSVC) e do Windows SDK (o `rc.exe` compila o ícone e o manifesto do exe).

```
cd native
cargo run                  # desenvolvimento (com console)
cargo build --release      # native\target\release\choc-native.exe
cargo test
cargo clippy --all-targets -- -D warnings
```

`core/` (`choc-core`) tem os módulos de sistema sem UI (áudio, rede, bandeja, gancho de teclado, configurações...): `cd core && cargo test`.

Opções do exe: `--restore-taskbar`, `--quit` (fecha o Choc aberto, devolvendo a barra do Windows), `--diag`, `--renderer <software|femtovg|skia>`.

## Lançar uma versão

1. Suba `version` em `native/Cargo.toml`.
2. `powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Notes "O que mudou"`

O script compila em release, gera o instalador NSIS (`packaging/installer.nsi`), assina com a chave minisign em `~/.tauri/choc.key` (a mesma da época do Tauri, via `tools/sign`), confere a assinatura com o código do atualizador, escreve o `latest.json` e publica com `gh release create`. `-DryRun` faz tudo menos publicar. Se o Choc estiver rodando de `native\target\release`, use `-TargetDir native\target-pkg` (o build não consegue sobrescrever um exe aberto). Precisa do NSIS (`makensis` no PATH ou em `%LOCALAPPDATA%\tauri\NSIS`) e do `gh` logado.

## Se a barra do Windows sumir e não voltar

O Choc devolve a barra do Windows ao sair, mesmo em caso de pânico, e o desinstalador também. Se o processo for morto à força:

```
%LOCALAPPDATA%\Choc\choc.exe --restore-taskbar
```

(ou `native\target\debug\choc-native.exe --restore-taskbar` num build local). Isso mostra a barra, restaura o auto-ocultar e desliga a preferência "ocultar".

Se o Choc for encerrado à força (Gerenciador de Tarefas, falha nativa), um processo vigia (`choc.exe --watchdog <pid>`, iniciado pelo próprio Choc) o reabre em cerca de 1 s; depois de 3 falhas em 2 minutos ele desiste e devolve a barra do Windows. Para desligar o vigia, defina `CHOC_WATCHDOG=0` (em builds de debug ele só liga com `CHOC_WATCHDOG=1`).

## Notificações

Ler as notificações do Windows exige identidade de pacote: um pacote esparso (`packaging/AppxManifest.xml`) cuja identidade está no manifesto do exe (`native/res/choc.exe.manifest`). O release (`scripts\release.ps1`) gera o `choc.msix` assinado com `packaging\pack-msix.ps1`, usando o certificado autoassinado `CN=ChocDev` de `CurrentUser\My` (precisa do Windows SDK; guarde o certificado com a chave privada, senão cada usuário terá de confiar num novo). O instalador copia o pacote, o `ChocDev.cer` e o `register-package.ps1` para a pasta do Choc e registra o pacote. Na instalação interativa ele explica e pede, uma vez, permissão de administrador para confiar no certificado. Atualizações e instalações silenciosas nunca pedem: só registram se o certificado já for confiável. Quem pulou essa etapa pode fazer depois em Configurações > Notificações > "Registrar no Windows" (o Choc reinicia). Para desenvolvimento: `powershell -ExecutionPolicy Bypass -File packaging\register.ps1` (usa `%LOCALAPPDATA%\Choc` por padrão; `-ExeDir` para outra pasta com um `choc.exe`).

## Onde fica cada coisa

- `native/src/main.rs`: início, instância única, saída (`quit()`), opções da linha de comando.
- `native/src/appbar.rs`, `layout.rs`, `autohide.rs`: encaixe da barra (borda, monitores, auto-ocultar).
- `native/src/bar.rs` e `native/ui/bar/`: a barra; `popups.rs`: os painéis (iniciar, bandeja, configurações rápidas, central de notificações, menus).
- `native/src/gel/`: o material Gel (captura GDI + filtro).
- `native/src/updater.rs`: atualização (latest.json, minisign).
- `core/src/windows_list.rs`, `icons.rs`, `pinned.rs`, `tray.rs`, `taskbar.rs`: janelas abertas, ícones, fixados (`%APPDATA%\dev.choc.bar\pinned.json`), host da bandeja, ocultar a barra do Windows.
- `packaging/`: instalador, pacote esparso, ícones. `docs/native-rewrite.md`: decisões da reescrita nativa.

## Microsoft Store (em preparação)

`packaging\pack-store.ps1` compila com a feature `store` (`cargo build --features store`) e gera `Choc-<versão>-store.msix`, um pacote MSIX completo assinado com o certificado `CN=ChocDev` só para testes locais. O que muda em relação ao instalador do GitHub:

- sem atualizador próprio (a Microsoft Store atualiza);
- "Iniciar com o Windows" usa a `StartupTask` do pacote, não a chave Run do registro;
- só Windows 11, e o manifesto do exe não traz a identidade do pacote esparso;
- a identidade em `packaging\store\AppxManifest.xml` (`Choc.Store.Dev`) é provisória: troque Name, Publisher e PublisherDisplayName pelos valores do Partner Center antes de enviar.

## Licença

[MIT](LICENSE).
