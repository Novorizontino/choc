//! Static launcher catalog: Windows settings/tools (src/launcher/systemItems.ts) and the power /
//! Choc actions (src/launcher/search.ts). Labels and keywords are verbatim from the web version.

use std::sync::OnceLock;

#[derive(Clone, Debug, PartialEq)]
pub enum SysAction {
  /// `shell.launch(target)`: ms-settings: URIs and protocol targets.
  Launch(String),
  /// `run_command(file, args, elevated)`.
  Run { file: &'static str, args: Option<&'static str>, elevated: bool },
}

#[derive(Clone, Debug)]
pub struct SystemItem {
  pub id: &'static str,
  pub name: &'static str,
  /// Synonyms (pt-BR and English); matched without accents.
  pub keywords: &'static [&'static str],
  /// Glyph id: apps gear wifi bluetooth network shield display sound bell battery disk clipboard
  /// windows remote info brush user clock globe keyboard game access lock update recovery key
  /// terminal tool device task printer mouse folder power search run chart registry font plane.
  pub glyph: &'static str,
  pub action: SysAction,
  /// Shows the "Admin" badge (UAC prompt).
  pub admin: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ActionId {
  Shutdown,
  Restart,
  /// Installs the pending Windows updates, then shuts down (offered only while some are pending).
  UpdateShutdown,
  /// Installs the pending Windows updates, then restarts.
  UpdateRestart,
  Sleep,
  Lock,
  Signout,
  /// Opens the Choc settings window.
  Settings,
  /// `ms-settings:`
  WinSettings,
}

impl ActionId {
  /// Name of the choc_core::launcher::power action, for the power ones.
  pub fn power_name(self) -> Option<&'static str> {
    Some(match self {
      ActionId::Shutdown => "shutdown",
      ActionId::Restart => "restart",
      ActionId::UpdateShutdown => "update-shutdown",
      ActionId::UpdateRestart => "update-restart",
      ActionId::Sleep => "sleep",
      ActionId::Lock => "lock",
      ActionId::Signout => "signout",
      _ => return None,
    })
  }
  /// Suffix of the history id ("act:<id>"); same strings as the web version.
  pub fn key(self) -> &'static str {
    match self {
      ActionId::Settings => "settings",
      ActionId::WinSettings => "winsettings",
      p => p.power_name().unwrap(),
    }
  }
}

#[derive(Clone, Debug)]
pub struct SystemAction {
  pub id: ActionId,
  pub label: &'static str,
  pub keywords: &'static [&'static str],
}

const fn act(id: ActionId, label: &'static str, keywords: &'static [&'static str]) -> SystemAction {
  SystemAction { id, label, keywords }
}

/// Shutdown, restart, sleep, lock, sign out (the launcher footer's power menu shows all five).
pub static POWER_ACTIONS: [SystemAction; 5] = [
  act(ActionId::Shutdown, "Desligar", &["desligar", "shutdown", "power off", "encerrar"]),
  act(ActionId::Restart, "Reiniciar", &["reiniciar", "restart", "reboot"]),
  act(ActionId::Sleep, "Suspender", &["suspender", "dormir", "sleep", "hibernar"]),
  act(ActionId::Lock, "Bloquear", &["bloquear", "lock", "trancar"]),
  act(ActionId::Signout, "Sair da conta", &["sair da conta", "sair", "logoff", "sign out", "encerrar sessao"]),
];

/// A shutdown or restart entry of the power menus: (action, label, glyph).
pub type PowerEntry = (ActionId, &'static str, &'static str);

/// The shutdown entries: "Desligar", or, while Windows has updates waiting for a reboot
/// (`choc_core::launcher::updates_pending`), "Atualizar e desligar" and "Desligar sem atualizar",
/// like Start's power button.
pub fn shutdown_entries(updates_pending: bool) -> Vec<PowerEntry> {
  if updates_pending {
    vec![
      (ActionId::UpdateShutdown, "Atualizar e desligar", "power"),
      (ActionId::Shutdown, "Desligar sem atualizar", "power"),
    ]
  } else {
    vec![(ActionId::Shutdown, "Desligar", "power")]
  }
}

/// The restart entries, the same way as `shutdown_entries`.
pub fn restart_entries(updates_pending: bool) -> Vec<PowerEntry> {
  if updates_pending {
    vec![
      (ActionId::UpdateRestart, "Atualizar e reiniciar", "update"),
      (ActionId::Restart, "Reiniciar sem atualizar", "update"),
    ]
  } else {
    vec![(ActionId::Restart, "Reiniciar", "update")]
  }
}

/// Power actions plus the two settings shortcuts.
pub fn system_actions() -> Vec<SystemAction> {
  let mut v = POWER_ACTIONS.to_vec();
  v.push(act(
    ActionId::Settings,
    "Configurações do ChocBar",
    &["configuracoes do choc", "choc", "preferencias", "ajustes"],
  ));
  v.push(act(
    ActionId::WinSettings,
    "Configurações do Windows",
    &["configuracoes do windows", "configuracoes", "windows", "settings", "painel de controle"],
  ));
  v
}

fn st(id: &'static str, name: &'static str, page: &str, glyph: &'static str, keywords: &'static [&'static str]) -> SystemItem {
  SystemItem { id, name, keywords, glyph, action: SysAction::Launch(format!("ms-settings:{page}")), admin: false }
}

fn tool(
  id: &'static str,
  name: &'static str,
  file: &'static str,
  glyph: &'static str,
  keywords: &'static [&'static str],
  args: Option<&'static str>,
  elevated: bool,
) -> SystemItem {
  SystemItem { id, name, keywords, glyph, action: SysAction::Run { file, args, elevated }, admin: elevated }
}

pub fn system_items() -> &'static [SystemItem] {
  static ITEMS: OnceLock<Vec<SystemItem>> = OnceLock::new();
  ITEMS.get_or_init(build)
}

pub fn system_item_by_id(id: &str) -> Option<&'static SystemItem> {
  system_items().iter().find(|i| i.id == id)
}

fn build() -> Vec<SystemItem> {
  vec![
    // Configurações > Aplicativos
    st("apps", "Remover programas (Aplicativos instalados)", "appsfeatures", "apps", &["desinstalar", "remover", "uninstall", "programas", "aplicativos", "apps", "instalados", "recursos"]),
    tool("appwiz", "Programas e Recursos (clássico)", "appwiz.cpl", "apps", &["desinstalar", "remover", "uninstall", "programas", "painel de controle", "recursos do windows"], None, false),
    st("defaultapps", "Aplicativos padrão", "defaultapps", "apps", &["default apps", "navegador padrao", "abrir com", "associacoes"]),
    st("startup", "Inicialização (aplicativos)", "startupapps", "apps", &["startup", "iniciar com o windows", "programas de inicializacao"]),
    // Rede
    st("wifi", "Wi-Fi", "network-wifi", "wifi", &["wireless", "sem fio", "redes", "internet"]),
    st("bluetooth", "Bluetooth e dispositivos", "bluetooth", "bluetooth", &["pareamento", "dispositivos", "devices", "fone"]),
    st("network", "Rede e Internet", "network", "network", &["network", "ethernet", "conexao", "internet"]),
    st("vpn", "VPN", "network-vpn", "network", &["rede privada virtual"]),
    st("proxy", "Proxy", "network-proxy", "network", &["servidor proxy"]),
    st("airplane", "Modo avião", "network-airplanemode", "plane", &["airplane", "aviao", "modo voo"]),
    // Sistema
    st("display", "Vídeo e tela (Exibição)", "display", "display", &["display", "resolucao", "monitor", "brilho", "escala", "tela", "night light", "luz noturna", "hdr"]),
    st("sound", "Som", "sound", "sound", &["audio", "volume", "alto-falante", "microfone", "sound"]),
    st("notifications", "Notificações", "notifications", "bell", &["notifications", "alertas", "nao perturbe", "foco"]),
    st("power", "Energia e bateria", "powersleep", "battery", &["energia", "bateria", "suspensao", "power", "battery", "sleep", "tela desligar"]),
    st("storage", "Armazenamento", "storagesense", "disk", &["storage", "disco", "espaco", "limpeza", "sensor de armazenamento"]),
    st("clipboard", "Área de transferência", "clipboard", "clipboard", &["clipboard", "historico", "copiar", "colar"]),
    st("multitasking", "Multitarefa", "multitasking", "windows", &["multitasking", "snap", "janelas", "areas de trabalho virtuais"]),
    st("remote", "Área de trabalho remota", "remotedesktop", "remote", &["remote desktop", "rdp", "acesso remoto"]),
    st("about", "Sobre (Informações do sistema)", "about", "info", &["about", "sobre", "informacoes do sistema", "versao do windows", "nome do pc", "processador", "ram", "especificacoes"]),
    tool("msinfo", "Informações do Sistema (msinfo32)", "msinfo32.exe", "info", &["system information", "hardware", "detalhes do sistema"], None, false),
    // Personalização
    st("personalization", "Personalização", "personalization", "brush", &["personalizar", "personalization", "aparencia"]),
    st("background", "Plano de fundo", "personalization-background", "brush", &["wallpaper", "papel de parede", "fundo", "background"]),
    st("colors", "Cores (modo claro e escuro)", "colors", "brush", &["cores", "colors", "modo escuro", "dark mode", "tema escuro", "transparencia", "cor de destaque"]),
    st("themes", "Temas", "themes", "brush", &["themes", "tema", "cursor do mouse", "sons do sistema"]),
    st("lockscreen", "Tela de bloqueio", "lockscreen", "lock", &["lock screen", "bloqueio"]),
    st("startmenu", "Iniciar (personalização)", "personalization-start", "windows", &["start menu", "menu iniciar", "pastas do iniciar"]),
    st("taskbar", "Barra de tarefas (Windows)", "taskbar", "windows", &["taskbar", "barra de tarefas", "icones da bandeja", "tray"]),
    st("fonts", "Fontes", "fonts", "font", &["fonts", "tipografia", "instalar fonte"]),
    // Contas
    st("account", "Contas: suas informações", "yourinfo", "user", &["accounts", "conta", "perfil", "foto da conta", "usuario"]),
    st("emailaccounts", "Contas: e-mail e contas", "emailandaccounts", "user", &["email", "e-mail", "contas de email"]),
    st("signin", "Contas: opções de entrada", "signinoptions", "key", &["sign-in", "senha", "pin", "windows hello", "biometria", "impressao digital", "login"]),
    st("family", "Contas: família", "family-group", "user", &["family", "familia", "controle dos pais", "outros usuarios"]),
    // Hora, idioma, jogos, acessibilidade
    st("datetime", "Data e hora", "dateandtime", "clock", &["date and time", "fuso horario", "relogio", "time zone", "horario"]),
    st("language", "Idioma e região", "regionlanguage", "globe", &["language", "region", "regiao", "idioma", "formato regional", "pais"]),
    st("typing", "Digitação (teclado)", "typing", "keyboard", &["typing", "teclado", "corretor", "autocorrecao", "texto preditivo"]),
    st("keyboardlayout", "Teclado (acessibilidade)", "easeofaccess-keyboard", "keyboard", &["teclas de aderencia", "teclado na tela", "keyboard"]),
    st("gaming", "Jogos", "gaming", "game", &["gaming", "games", "xbox"]),
    st("gamebar", "Jogos: Xbox Game Bar", "gaming-gamebar", "game", &["game bar", "gravar tela", "captura"]),
    st("gamemode", "Jogos: Modo de Jogo", "gaming-gamemode", "game", &["game mode", "desempenho"]),
    st("accessibility", "Acessibilidade", "easeofaccess", "access", &["accessibility", "facilidade de acesso"]),
    st("textsize", "Acessibilidade: tamanho do texto", "easeofaccess-display", "access", &["text size", "fonte maior", "aumentar texto", "letra grande"]),
    st("magnifier", "Acessibilidade: Ampliador", "easeofaccess-magnifier", "access", &["magnifier", "lupa", "zoom"]),
    st("narrator", "Acessibilidade: Narrador", "easeofaccess-narrator", "access", &["narrator", "leitor de tela", "voz"]),
    st("contrast", "Acessibilidade: temas de contraste", "easeofaccess-highcontrast", "access", &["high contrast", "alto contraste", "contraste"]),
    // Privacidade, segurança, update
    st("privacy", "Privacidade e segurança", "privacy", "shield", &["privacy", "seguranca", "permissoes", "camera", "microfone", "localizacao"]),
    SystemItem {
      id: "defender",
      name: "Segurança do Windows",
      keywords: &["windows security", "defender", "antivirus", "virus", "firewall", "protecao"],
      glyph: "shield",
      action: SysAction::Launch("windowsdefender:".into()),
      admin: false,
    },
    st("update", "Windows Update", "windowsupdate", "update", &["atualizar", "atualizacoes", "update", "upgrade"]),
    st("recovery", "Recuperação", "recovery", "recovery", &["recovery", "restaurar", "redefinir o pc", "reset", "formatar", "inicializacao avancada"]),
    st("activation", "Ativação", "activation", "key", &["activation", "ativar o windows", "licenca", "chave do produto"]),
    // Ferramentas
    tool("control", "Painel de Controle", "control.exe", "tool", &["control panel", "painel"], None, false),
    tool("devmgmt", "Gerenciador de Dispositivos", "devmgmt.msc", "device", &["device manager", "drivers", "hardware", "driver"], None, false),
    tool("diskmgmt", "Gerenciamento de Disco", "diskmgmt.msc", "disk", &["disk management", "particoes", "formatar", "volumes", "hd", "ssd"], None, false),
    tool("compmgmt", "Gerenciamento do Computador", "compmgmt.msc", "tool", &["computer management", "gerenciar"], None, false),
    tool("eventvwr", "Visualizador de Eventos", "eventvwr.msc", "chart", &["event viewer", "logs", "registros", "erros"], None, false),
    tool("services", "Serviços", "services.msc", "tool", &["services", "servicos do windows"], None, false),
    tool("taskmgr", "Gerenciador de Tarefas", "taskmgr.exe", "chart", &["task manager", "processos", "desempenho", "finalizar tarefa", "cpu", "memoria"], None, false),
    tool("regedit", "Editor do Registro", "regedit.exe", "registry", &["registry", "regedit", "registro do windows"], None, true),
    tool("wt", "Terminal", "wt.exe", "terminal", &["terminal", "console", "cmd", "powershell", "windows terminal"], None, false),
    tool("wt-admin", "Terminal (Admin)", "wt.exe", "terminal", &["terminal", "administrador", "admin", "elevado", "console"], None, true),
    tool("powershell", "PowerShell", "powershell.exe", "terminal", &["ps", "shell", "script"], None, false),
    tool("cmd", "Prompt de Comando", "cmd.exe", "terminal", &["cmd", "command prompt", "dos", "console"], None, false),
    tool("run", "Executar", "explorer.exe", "run", &["run", "executar comando", "win+r"], Some("shell:::{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}"), false),
    tool("powercpl", "Opções de energia (clássico)", "powercfg.cpl", "battery", &["power options", "plano de energia", "energia", "botao liga/desliga"], None, false),
    tool("ncpa", "Conexões de rede (clássico)", "ncpa.cpl", "network", &["network connections", "adaptadores de rede", "ip", "dns", "ethernet"], None, false),
    tool("sysdm", "Propriedades do sistema", "sysdm.cpl", "info", &["system properties", "nome do computador", "desempenho", "protecao do sistema", "avancado"], None, false),
    tool("envvars", "Variáveis de ambiente", "rundll32.exe", "tool", &["environment variables", "path", "variaveis", "env"], Some("sysdm.cpl,EditEnvironmentVariables"), false),
    tool("firewall", "Firewall do Windows", "firewall.cpl", "shield", &["firewall", "portas", "regras de entrada"], None, false),
    tool("cleanmgr", "Limpeza de Disco", "cleanmgr.exe", "disk", &["disk cleanup", "liberar espaco", "arquivos temporarios", "lixeira"], None, false),
    tool("dfrgui", "Desfragmentar e Otimizar Unidades", "dfrgui.exe", "disk", &["defrag", "otimizar", "trim", "desfragmentador"], None, false),
    tool("taskschd", "Agendador de Tarefas", "taskschd.msc", "clock", &["task scheduler", "agendar", "tarefas agendadas"], None, false),
    tool("resmon", "Monitor de Recursos", "resmon.exe", "chart", &["resource monitor", "uso de disco", "rede", "processos"], None, false),
    tool("lusrmgr", "Usuários e Grupos Locais", "lusrmgr.msc", "user", &["local users", "usuarios", "grupos", "administradores"], None, false),
    tool("gpedit", "Política de Grupo", "gpedit.msc", "tool", &["group policy", "gpo", "politicas locais"], None, false),
    tool("credman", "Gerenciador de Credenciais", "control.exe", "key", &["credential manager", "senhas salvas", "credenciais", "cofre"], Some("/name Microsoft.CredentialManager"), false),
    tool("printers", "Dispositivos e Impressoras", "control.exe", "printer", &["printers", "impressora", "scanner", "devices and printers"], Some("printers"), false),
    tool("mouse", "Mouse", "main.cpl", "mouse", &["mouse", "ponteiro", "cursor", "botoes do mouse", "velocidade"], None, false),
    tool("admintools", "Ferramentas do Windows", "control.exe", "tool", &["administrative tools", "ferramentas administrativas", "admintools"], Some("admintools"), false),
  ]
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn shutdown_and_restart_split_only_while_updates_are_pending() {
    let labels = |v: Vec<PowerEntry>| v.into_iter().map(|(_, l, _)| l).collect::<Vec<_>>();
    assert_eq!(labels(shutdown_entries(false)), ["Desligar"]);
    assert_eq!(labels(restart_entries(false)), ["Reiniciar"]);
    assert_eq!(labels(shutdown_entries(true)), ["Atualizar e desligar", "Desligar sem atualizar"]);
    assert_eq!(labels(restart_entries(true)), ["Atualizar e reiniciar", "Reiniciar sem atualizar"]);
    let ids: Vec<ActionId> = shutdown_entries(true).into_iter().chain(restart_entries(true)).map(|(id, _, _)| id).collect();
    assert_eq!(ids, [ActionId::UpdateShutdown, ActionId::Shutdown, ActionId::UpdateRestart, ActionId::Restart]);
    let names: Vec<_> = ids.iter().map(|id| id.power_name().unwrap()).collect();
    assert_eq!(names, ["update-shutdown", "shutdown", "update-restart", "restart"]);
  }
}
