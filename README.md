# Choc

Barra de tarefas no topo da tela para Windows 11, feita com Tauri 2 + React + Vite, com o visual Gel do Novorizontino.

## Instalar

Baixe o instalador em [Releases](https://github.com/Novorizontino/choc/releases/latest). O app se atualiza sozinho pelos releases deste repositório.

## Rodar

```
npm install
npx tauri dev        # desenvolvimento
npx tauri build      # instalador em src-tauri/target/release/bundle/nsis
```

## Se a barra do Windows sumir e não voltar

Choc devolve a barra do Windows ao sair, mesmo em caso de pânico. Se o processo for morto à força:

```
src-tauri\target\debug\choc.exe --restore-taskbar
```

(ou `release\choc.exe`). Isso mostra a barra, restaura o auto-ocultar e desliga a preferência "ocultar".

## Onde fica cada coisa

- `src/shell.ts`: contrato entre a UI e o Rust (comandos e eventos).
- `src-tauri/src/appbar.rs`: encaixe no topo como AppBar (reserva a área de trabalho).
- `src-tauri/core/src/windows_list.rs`: janelas abertas, foco, minimizar, abrir apps.
- `src-tauri/core/src/icons.rs`: ícones em PNG (cache).
- `src-tauri/core/src/pinned.rs`: fixados, em `%APPDATA%\dev.choc.bar\pinned.json` (a primeira execução copia os fixados da barra do Windows).
- `src-tauri/core/src/tray.rs`: host da bandeja (janela `Shell_TrayWnd` própria que repassa tudo à Explorer); a janelinha da bandeja fica em `src-tauri/src/tray_flyout.rs`.
- `src-tauri/core/src/taskbar.rs`: ocultar/mostrar a barra do Windows.
- `src-tauri/src/shortcuts.rs`: Iniciar, Pesquisa, Visão de Tarefas, Configurações rápidas, Notificações, Mostrar área de trabalho.

## Limitações conhecidas

- Só o monitor principal.
- O desfoque vem do acrílico nativo do Windows; o CSS faz o brilho, as bordas e o reflexo do Gel.
- Iniciar, Pesquisa e Configurações rápidas abrem os painéis do próprio Windows, na posição deles.
- Apps que posicionam o menu ao lado do ícone da bandeja podem abri-lo no lugar errado.

## Licença

[MIT](LICENSE).
