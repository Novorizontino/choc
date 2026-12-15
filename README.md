# ChocBar

Uma barra de tarefas nova para o Windows 11, com o visual de vidro Gel. O ChocBar substitui a barra do Windows e reúne num lugar só o menu Iniciar, a bandeja, os controles rápidos, as notificações e o histórico da área de transferência.

<!-- Capturas de tela: adicionar em docs/img/ e mostrar aqui. -->

## O que ele faz

- **Barra no topo ou embaixo**, em todos os monitores, com ocultação automática se você quiser. Também tem um estilo parecido com o do Mac, com barra de menus em cima e dock embaixo, e uma opção para ter essa barra de menus no topo em qualquer estilo (a de baixo fica só com os apps).
- **Iniciar e busca próprios:** a tecla Windows abre o iniciador do ChocBar, que acha aplicativos, configurações e pesquisa na web.
- **Controles rápidos:** Wi-Fi, Bluetooth, som, brilho, bateria e mídia em reprodução.
- **Central de notificações**, com as notificações do Windows.
- **Área de transferência (Win+V)**, menu Projetar (Win+P), Transmitir (Win+K) e menu rápido (Win+X).
- **Aparência:** vidro Gel com desfoque e refração, tema claro ou escuro, cor de destaque e vários estilos de barra.

Cada atalho pode ficar com o ChocBar ou voltar para o Windows em Configurações > Atalhos.

## Requisitos

Windows 11. O ChocBar não funciona no Windows 10.

## Instalar

Baixe o instalador em [Releases](https://github.com/Novorizontino/choc/releases/latest) e abra o arquivo. Ele instala só para o seu usuário, sem pedir senha de administrador, e o ChocBar se atualiza sozinho quando sai uma versão nova.

Na primeira vez, o instalador oferece ativar as notificações do Windows na central do ChocBar. Isso pede permissão de administrador uma vez. Se você pular essa etapa, dá para ativar depois em Configurações > Notificações.

## Configurar

Pressione a tecla Windows e procure "Configurações do ChocBar", ou abra o ChocBar de novo pelo atalho dele. Para fechar o ChocBar e voltar à barra do Windows, use Configurações > Sobre > Sair do ChocBar.

## Se algo der errado

- **O ChocBar fechou sozinho:** ele volta em cerca de um segundo. Se cair várias vezes seguidas, desiste e devolve a barra do Windows.
- **A barra do Windows sumiu e não voltou:** pressione Win+R e rode `%LOCALAPPDATA%\Choc\choc.exe --restore-taskbar`.
- **Para relatar um problema:** abra uma [issue](https://github.com/Novorizontino/choc/issues/new/choose) e anexe o arquivo de log. Ele fica em Configurações > Sobre > Abrir pasta de logs.

## Privacidade

O ChocBar roda só no seu computador e não envia dados de uso. Os detalhes estão em [PRIVACY.md](PRIVACY.md).

## Desenvolvimento

Como compilar, testar e publicar: [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

## Licença

Software proprietário, todos os direitos reservados. Veja [LICENSE](LICENSE).
