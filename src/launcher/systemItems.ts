import { shell } from '../shell'
import { run } from '../util'
import { norm, score } from './search'

export type SysGlyph =
  | 'apps' | 'gear' | 'wifi' | 'bluetooth' | 'network' | 'shield' | 'display' | 'sound' | 'bell' | 'battery'
  | 'disk' | 'clipboard' | 'windows' | 'remote' | 'info' | 'brush' | 'user' | 'clock' | 'globe' | 'keyboard'
  | 'game' | 'access' | 'lock' | 'update' | 'recovery' | 'key' | 'terminal' | 'tool' | 'device' | 'task'
  | 'printer' | 'mouse' | 'folder' | 'power' | 'search' | 'run' | 'chart' | 'registry' | 'font' | 'plane'

export type SysAction =
  | { kind: 'launch'; target: string }
  | { kind: 'run'; file: string; args: string | null; elevated: boolean }

export interface SystemItem {
  id: string
  name: string
  /** Synonyms (pt-BR and English); matched without accents. */
  keywords: string[]
  glyph: SysGlyph
  action: SysAction
  /** Shows the "Admin" badge (UAC prompt). */
  admin?: boolean
}

const st = (id: string, name: string, page: string, glyph: SysGlyph, keywords: string[] = []): SystemItem => ({
  id,
  name,
  keywords,
  glyph,
  action: { kind: 'launch', target: `ms-settings:${page}` },
})
const tool = (
  id: string,
  name: string,
  file: string,
  glyph: SysGlyph,
  keywords: string[] = [],
  args: string | null = null,
  elevated = false,
): SystemItem => ({
  id,
  name,
  keywords,
  glyph,
  action: { kind: 'run', file, args, elevated },
  admin: elevated || undefined,
})

export const SYSTEM_ITEMS: SystemItem[] = [
  // Configurações > Aplicativos
  st('apps', 'Remover programas (Aplicativos instalados)', 'appsfeatures', 'apps', ['desinstalar', 'remover', 'uninstall', 'programas', 'aplicativos', 'apps', 'instalados', 'recursos']),
  tool('appwiz', 'Programas e Recursos (clássico)', 'appwiz.cpl', 'apps', ['desinstalar', 'remover', 'uninstall', 'programas', 'painel de controle', 'recursos do windows']),
  st('defaultapps', 'Aplicativos padrão', 'defaultapps', 'apps', ['default apps', 'navegador padrao', 'abrir com', 'associacoes']),
  st('startup', 'Inicialização (aplicativos)', 'startupapps', 'apps', ['startup', 'iniciar com o windows', 'programas de inicializacao']),
  // Rede
  st('wifi', 'Wi-Fi', 'network-wifi', 'wifi', ['wireless', 'sem fio', 'redes', 'internet']),
  st('bluetooth', 'Bluetooth e dispositivos', 'bluetooth', 'bluetooth', ['pareamento', 'dispositivos', 'devices', 'fone']),
  st('network', 'Rede e Internet', 'network', 'network', ['network', 'ethernet', 'conexao', 'internet']),
  st('vpn', 'VPN', 'network-vpn', 'network', ['rede privada virtual']),
  st('proxy', 'Proxy', 'network-proxy', 'network', ['servidor proxy']),
  st('airplane', 'Modo avião', 'network-airplanemode', 'plane', ['airplane', 'aviao', 'modo voo']),
  // Sistema
  st('display', 'Vídeo e tela (Exibição)', 'display', 'display', ['display', 'resolucao', 'monitor', 'brilho', 'escala', 'tela', 'night light', 'luz noturna', 'hdr']),
  st('sound', 'Som', 'sound', 'sound', ['audio', 'volume', 'alto-falante', 'microfone', 'sound']),
  st('notifications', 'Notificações', 'notifications', 'bell', ['notifications', 'alertas', 'nao perturbe', 'foco']),
  st('power', 'Energia e bateria', 'powersleep', 'battery', ['energia', 'bateria', 'suspensao', 'power', 'battery', 'sleep', 'tela desligar']),
  st('storage', 'Armazenamento', 'storagesense', 'disk', ['storage', 'disco', 'espaco', 'limpeza', 'sensor de armazenamento']),
  st('clipboard', 'Área de transferência', 'clipboard', 'clipboard', ['clipboard', 'historico', 'copiar', 'colar']),
  st('multitasking', 'Multitarefa', 'multitasking', 'windows', ['multitasking', 'snap', 'janelas', 'areas de trabalho virtuais']),
  st('remote', 'Área de trabalho remota', 'remotedesktop', 'remote', ['remote desktop', 'rdp', 'acesso remoto']),
  st('about', 'Sobre (Informações do sistema)', 'about', 'info', ['about', 'sobre', 'informacoes do sistema', 'versao do windows', 'nome do pc', 'processador', 'ram', 'especificacoes']),
  tool('msinfo', 'Informações do Sistema (msinfo32)', 'msinfo32.exe', 'info', ['system information', 'hardware', 'detalhes do sistema']),
  // Personalização
  st('personalization', 'Personalização', 'personalization', 'brush', ['personalizar', 'personalization', 'aparencia']),
  st('background', 'Plano de fundo', 'personalization-background', 'brush', ['wallpaper', 'papel de parede', 'fundo', 'background']),
  st('colors', 'Cores (modo claro e escuro)', 'colors', 'brush', ['cores', 'colors', 'modo escuro', 'dark mode', 'tema escuro', 'transparencia', 'cor de destaque']),
  st('themes', 'Temas', 'themes', 'brush', ['themes', 'tema', 'cursor do mouse', 'sons do sistema']),
  st('lockscreen', 'Tela de bloqueio', 'lockscreen', 'lock', ['lock screen', 'bloqueio']),
  st('startmenu', 'Iniciar (personalização)', 'personalization-start', 'windows', ['start menu', 'menu iniciar', 'pastas do iniciar']),
  st('taskbar', 'Barra de tarefas (Windows)', 'taskbar', 'windows', ['taskbar', 'barra de tarefas', 'icones da bandeja', 'tray']),
  st('fonts', 'Fontes', 'fonts', 'font', ['fonts', 'tipografia', 'instalar fonte']),
  // Contas
  st('account', 'Contas: suas informações', 'yourinfo', 'user', ['accounts', 'conta', 'perfil', 'foto da conta', 'usuario']),
  st('emailaccounts', 'Contas: e-mail e contas', 'emailandaccounts', 'user', ['email', 'e-mail', 'contas de email']),
  st('signin', 'Contas: opções de entrada', 'signinoptions', 'key', ['sign-in', 'senha', 'pin', 'windows hello', 'biometria', 'impressao digital', 'login']),
  st('family', 'Contas: família', 'family-group', 'user', ['family', 'familia', 'controle dos pais', 'outros usuarios']),
  // Hora, idioma, jogos, acessibilidade
  st('datetime', 'Data e hora', 'dateandtime', 'clock', ['date and time', 'fuso horario', 'relogio', 'time zone', 'horario']),
  st('language', 'Idioma e região', 'regionlanguage', 'globe', ['language', 'region', 'regiao', 'idioma', 'formato regional', 'pais']),
  st('typing', 'Digitação (teclado)', 'typing', 'keyboard', ['typing', 'teclado', 'corretor', 'autocorrecao', 'texto preditivo']),
  st('keyboardlayout', 'Teclado (acessibilidade)', 'easeofaccess-keyboard', 'keyboard', ['teclas de aderencia', 'teclado na tela', 'keyboard']),
  st('gaming', 'Jogos', 'gaming', 'game', ['gaming', 'games', 'xbox']),
  st('gamebar', 'Jogos: Xbox Game Bar', 'gaming-gamebar', 'game', ['game bar', 'gravar tela', 'captura']),
  st('gamemode', 'Jogos: Modo de Jogo', 'gaming-gamemode', 'game', ['game mode', 'desempenho']),
  st('accessibility', 'Acessibilidade', 'easeofaccess', 'access', ['accessibility', 'facilidade de acesso']),
  st('textsize', 'Acessibilidade: tamanho do texto', 'easeofaccess-display', 'access', ['text size', 'fonte maior', 'aumentar texto', 'letra grande']),
  st('magnifier', 'Acessibilidade: Ampliador', 'easeofaccess-magnifier', 'access', ['magnifier', 'lupa', 'zoom']),
  st('narrator', 'Acessibilidade: Narrador', 'easeofaccess-narrator', 'access', ['narrator', 'leitor de tela', 'voz']),
  st('contrast', 'Acessibilidade: temas de contraste', 'easeofaccess-highcontrast', 'access', ['high contrast', 'alto contraste', 'contraste']),
  // Privacidade, segurança, update
  st('privacy', 'Privacidade e segurança', 'privacy', 'shield', ['privacy', 'seguranca', 'permissoes', 'camera', 'microfone', 'localizacao']),
  {
    id: 'defender',
    name: 'Segurança do Windows',
    keywords: ['windows security', 'defender', 'antivirus', 'virus', 'firewall', 'protecao'],
    glyph: 'shield',
    action: { kind: 'launch', target: 'windowsdefender:' },
  },
  st('update', 'Windows Update', 'windowsupdate', 'update', ['atualizar', 'atualizacoes', 'update', 'upgrade']),
  st('recovery', 'Recuperação', 'recovery', 'recovery', ['recovery', 'restaurar', 'redefinir o pc', 'reset', 'formatar', 'inicializacao avancada']),
  st('activation', 'Ativação', 'activation', 'key', ['activation', 'ativar o windows', 'licenca', 'chave do produto']),
  // Ferramentas
  tool('control', 'Painel de Controle', 'control.exe', 'tool', ['control panel', 'painel']),
  tool('devmgmt', 'Gerenciador de Dispositivos', 'devmgmt.msc', 'device', ['device manager', 'drivers', 'hardware', 'driver']),
  tool('diskmgmt', 'Gerenciamento de Disco', 'diskmgmt.msc', 'disk', ['disk management', 'particoes', 'formatar', 'volumes', 'hd', 'ssd']),
  tool('compmgmt', 'Gerenciamento do Computador', 'compmgmt.msc', 'tool', ['computer management', 'gerenciar']),
  tool('eventvwr', 'Visualizador de Eventos', 'eventvwr.msc', 'chart', ['event viewer', 'logs', 'registros', 'erros']),
  tool('services', 'Serviços', 'services.msc', 'tool', ['services', 'servicos do windows']),
  tool('taskmgr', 'Gerenciador de Tarefas', 'taskmgr.exe', 'chart', ['task manager', 'processos', 'desempenho', 'finalizar tarefa', 'cpu', 'memoria']),
  tool('regedit', 'Editor do Registro', 'regedit.exe', 'registry', ['registry', 'regedit', 'registro do windows'], null, true),
  tool('wt', 'Terminal', 'wt.exe', 'terminal', ['terminal', 'console', 'cmd', 'powershell', 'windows terminal']),
  tool('wt-admin', 'Terminal (Admin)', 'wt.exe', 'terminal', ['terminal', 'administrador', 'admin', 'elevado', 'console'], null, true),
  tool('powershell', 'PowerShell', 'powershell.exe', 'terminal', ['ps', 'shell', 'script']),
  tool('cmd', 'Prompt de Comando', 'cmd.exe', 'terminal', ['cmd', 'command prompt', 'dos', 'console']),
  tool('run', 'Executar', 'explorer.exe', 'run', ['run', 'executar comando', 'win+r'], 'shell:::{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}'),
  tool('powercpl', 'Opções de energia (clássico)', 'powercfg.cpl', 'battery', ['power options', 'plano de energia', 'energia', 'botao liga/desliga']),
  tool('ncpa', 'Conexões de rede (clássico)', 'ncpa.cpl', 'network', ['network connections', 'adaptadores de rede', 'ip', 'dns', 'ethernet']),
  tool('sysdm', 'Propriedades do sistema', 'sysdm.cpl', 'info', ['system properties', 'nome do computador', 'desempenho', 'protecao do sistema', 'avancado']),
  tool('envvars', 'Variáveis de ambiente', 'rundll32.exe', 'tool', ['environment variables', 'path', 'variaveis', 'env'], 'sysdm.cpl,EditEnvironmentVariables'),
  tool('firewall', 'Firewall do Windows', 'firewall.cpl', 'shield', ['firewall', 'portas', 'regras de entrada']),
  tool('cleanmgr', 'Limpeza de Disco', 'cleanmgr.exe', 'disk', ['disk cleanup', 'liberar espaco', 'arquivos temporarios', 'lixeira']),
  tool('dfrgui', 'Desfragmentar e Otimizar Unidades', 'dfrgui.exe', 'disk', ['defrag', 'otimizar', 'trim', 'desfragmentador']),
  tool('taskschd', 'Agendador de Tarefas', 'taskschd.msc', 'clock', ['task scheduler', 'agendar', 'tarefas agendadas']),
  tool('resmon', 'Monitor de Recursos', 'resmon.exe', 'chart', ['resource monitor', 'uso de disco', 'rede', 'processos']),
  tool('lusrmgr', 'Usuários e Grupos Locais', 'lusrmgr.msc', 'user', ['local users', 'usuarios', 'grupos', 'administradores']),
  tool('gpedit', 'Política de Grupo', 'gpedit.msc', 'tool', ['group policy', 'gpo', 'politicas locais']),
  tool('credman', 'Gerenciador de Credenciais', 'control.exe', 'key', ['credential manager', 'senhas salvas', 'credenciais', 'cofre'], '/name Microsoft.CredentialManager'),
  tool('printers', 'Dispositivos e Impressoras', 'control.exe', 'printer', ['printers', 'impressora', 'scanner', 'devices and printers'], 'printers'),
  tool('mouse', 'Mouse', 'main.cpl', 'mouse', ['mouse', 'ponteiro', 'cursor', 'botoes do mouse', 'velocidade']),
  tool('admintools', 'Ferramentas do Windows', 'control.exe', 'tool', ['administrative tools', 'ferramentas administrativas', 'admintools'], 'admintools'),
]

export const systemItemById = (id: string): SystemItem => {
  const it = SYSTEM_ITEMS.find((i) => i.id === id)
  if (!it) throw new Error(`unknown system item ${id}`)
  return it
}

/** Items matching the query, best first (names and keywords; substring or better). */
export function matchSystem(q: string, limit = 6): SystemItem[] {
  const nq = norm(q.trim())
  if (nq.length < 2) return []
  return SYSTEM_ITEMS.map((it) => ({
    it,
    s: Math.max(score(norm(it.name), nq), ...it.keywords.map((k) => score(norm(k), nq) - 40)),
  }))
    .filter((x) => x.s >= 560)
    .sort((a, b) => b.s - a.s)
    .slice(0, limit)
    .map((x) => x.it)
}

/** Runs a catalog action through the backend (no-op outside Tauri). */
export function runSysAction(a: SysAction) {
  if (a.kind === 'launch') run(() => shell.launch(a.target))
  else run(() => shell.runCommand(a.file, a.args, a.elevated))
}
