# Privacidade do Choc

Última atualização: 7 de dezembro de 2026.

O Choc é uma barra de tarefas para o Windows 11. Ele roda só no seu computador, não tem conta nem servidor próprio e não coleta nem envia dados de uso, estatísticas ou relatórios de erro.

## O que o Choc lê no seu computador

Para funcionar como barra de tarefas, o Choc lê:

- **Janelas e aplicativos abertos**, para mostrar os botões da barra.
- **Ícones da bandeja do sistema**, para mostrá-los no menu da bandeja.
- **Notificações do Windows**, só se você permitir o acesso. Elas aparecem na central do Choc e não são gravadas em disco.
- **Área de transferência**, para o histórico do Win+V. O Choc usa o histórico do próprio Windows. Se o Windows recusar, o Choc guarda as últimas 25 cópias só na memória, e elas somem quando ele fecha.
- **Teclado**, para responder à tecla Windows e a atalhos como Win+V e Win+N. O Choc não grava o que você digita.
- **Rede, som, bateria, brilho e mídia em reprodução**, para os controles rápidos. O nome da rede Wi-Fi exige a permissão de localização do Windows: o Choc a usa só para mostrar esse nome e não lê a sua localização.

## O que o Choc grava

Tudo fica no seu computador:

- **Configurações e aplicativos fixados**, em `%APPDATA%\dev.choc.bar`.
- **Histórico do iniciador** (quais aplicativos você abriu e quando, para ordenar as sugestões), em `%APPDATA%\dev.choc.bar\usage.json`.
- **Registros de erro (logs)**, em `%LOCALAPPDATA%\Choc\logs`. Eles contêm mensagens técnicas, como falhas e o início e o fim do programa, e não incluem o que você digita nem o conteúdo de notificações ou da área de transferência. Os logs saem do seu computador só se você mesmo enviar o arquivo ao relatar um problema.

Para apagar tudo, desinstale o Choc e exclua essas pastas.

## O que sai do seu computador

- **Atualizações** (versão baixada pelo GitHub): o Choc consulta `github.com` para saber se há versão nova e baixa o instalador de lá. O GitHub recebe o mesmo que recebe de qualquer visita, como o seu endereço IP. A versão da Microsoft Store não faz essa consulta: as atualizações vêm pela Store.
- **Pesquisa na web**: quando você pesquisa na web pelo iniciador, o Choc abre o seu navegador no buscador escolhido nas configurações (Google, Bing ou DuckDuckGo). A partir daí vale a política do buscador.

Nada mais é enviado.

## Contato

Dúvidas ou problemas: abra uma issue em <https://github.com/Novorizontino/choc/issues>.
