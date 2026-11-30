import { useEffect, useState } from 'react'
import { events, shell, type NotificationAccess, type Settings, type UpdateInfo } from '../shell'
import { getVersion } from '@tauri-apps/api/app'
import { isTauri, run } from '../util'
import { Toggle } from '../ui/Toggle'
import { Slider } from '../ui/Slider'
import { Segmented } from '../ui/Segmented'
import { MiniBar } from './MiniBar'
import { EdgeIcon } from '../icons'

export type Update = (patch: Partial<Settings>, delay?: number) => void
interface P {
  s: Settings
  set: Update
}

const SLIDER_DELAY = 150
const SWATCHES: { name: string; color: string }[] = [
  { name: 'Cinza', color: '#8e8e93' },
  { name: 'Azul', color: '#3b82f6' },
  { name: 'Azul elétrico', color: '#2f6bff' },
  { name: 'Violeta', color: '#8b5cf6' },
  { name: 'Rosa', color: '#ec4899' },
  { name: 'Vermelho', color: '#ef4444' },
  { name: 'Laranja', color: '#f97316' },
  { name: 'Âmbar', color: '#f59e0b' },
  { name: 'Verde', color: '#22c55e' },
  { name: 'Turquesa', color: '#14b8a6' },
  { name: 'Ardósia', color: '#64748b' },
]
const pct = (n: number) => `${Math.round(n * 100)}%`

export function Appearance({ s, set }: P) {
  const isPreset = SWATCHES.some((w) => w.color === s.accent.toLowerCase())
  return (
    <>
      <MiniBar s={s} />
      <div className="row row--stack">
        <span className="row__label" id="accent-l">
          Cor de destaque
        </span>
        <div className="swatches" role="radiogroup" aria-labelledby="accent-l">
          {SWATCHES.map((w) => (
            <button
              key={w.color}
              type="button"
              role="radio"
              aria-checked={s.accent.toLowerCase() === w.color}
              aria-label={w.name}
              title={w.name}
              className="swatch"
              style={{ background: w.color }}
              onClick={() => set({ accent: w.color })}
            />
          ))}
          <label className="swatch swatch--custom" data-on={!isPreset || undefined} title="Cor personalizada">
            <input
              type="color"
              aria-label="Cor personalizada"
              value={s.accent}
              onChange={(e) => set({ accent: e.target.value }, SLIDER_DELAY)}
            />
          </label>
        </div>
      </div>
      <Slider
        label="Opacidade da cor da barra"
        hint="Quanto da camada colorida cobre o material nativo"
        min={0}
        max={100}
        value={Math.round(s.tintOpacity * 100)}
        display={pct(s.tintOpacity)}
        onChange={(v) => set({ tintOpacity: v / 100 }, SLIDER_DELAY)}
      />
      <Slider
        label="Intensidade do destaque"
        hint="0% deixa o vidro cinza neutro"
        min={0}
        max={100}
        value={Math.round(s.accentTint * 100)}
        display={pct(s.accentTint)}
        onChange={(v) => set({ accentTint: v / 100 }, SLIDER_DELAY)}
      />
      <Segmented
        label="Material"
        value={s.material}
        onChange={(material) => set({ material })}
        options={[
          { value: 'acrylic', label: 'Acrílico' },
          { value: 'mica', label: 'Mica' },
          { value: 'blur', label: 'Desfoque' },
          { value: 'gel', label: 'Gel' },
          { value: 'none', label: 'Nenhum' },
        ]}
      />
      {s.material === 'gel' && (
        <>
          <Slider
            label="Refração"
            hint="Quanto o gel entorta o que está atrás da janela"
            min={0}
            max={100}
            value={Math.round(s.gelRefraction * 100)}
            display={pct(s.gelRefraction)}
            onChange={(v) => set({ gelRefraction: v / 100 }, SLIDER_DELAY)}
          />
          <Slider
            label="Desfoque do gel"
            min={0}
            max={100}
            value={Math.round(s.gelBlur * 100)}
            display={pct(s.gelBlur)}
            onChange={(v) => set({ gelBlur: v / 100 }, SLIDER_DELAY)}
          />
          <p className="row__hint">Com o Gel ativo, as janelas do Choc não aparecem em prints e gravações.</p>
        </>
      )}
      <Segmented
        label="Tema"
        value={s.theme}
        onChange={(theme) => set({ theme })}
        options={[
          { value: 'auto', label: 'Automático' },
          { value: 'dark', label: 'Escuro' },
          { value: 'light', label: 'Claro' },
        ]}
      />
    </>
  )
}

export function BarSection({ s, set }: P) {
  return (
    <>
      <MiniBar s={s} />
      <Segmented
        label="Posição da barra"
        value={s.barPosition}
        onChange={(barPosition) => set({ barPosition })}
        options={[
          { value: 'top', label: <><EdgeIcon edge="top" /> Topo</>, title: 'Topo da tela' },
          { value: 'bottom', label: <><EdgeIcon edge="bottom" /> Embaixo</>, title: 'Embaixo na tela' },
          { value: 'left', label: <><EdgeIcon edge="left" /> Esquerda</>, title: 'Borda esquerda' },
          { value: 'right', label: <><EdgeIcon edge="right" /> Direita</>, title: 'Borda direita' },
        ]}
      />
      <Toggle
        label="Mostrar em todos os monitores"
        checked={s.barAllMonitors}
        onChange={(v) => set({ barAllMonitors: v })}
      />
      <Toggle
        label="Ocultar automaticamente"
        hint="A barra some e volta quando o mouse encosta na borda"
        checked={s.barAutoHide}
        onChange={(v) => set({ barAutoHide: v })}
      />
      <Slider
        label="Espessura da barra"
        min={32}
        max={56}
        value={s.barHeight}
        display={`${s.barHeight} px`}
        onChange={(barHeight) => set({ barHeight }, SLIDER_DELAY)}
      />
      <Segmented
        label="Alinhamento dos aplicativos"
        value={s.appAlignment}
        onChange={(appAlignment) => set({ appAlignment })}
        options={[
          { value: 'left', label: 'Esquerda' },
          { value: 'center', label: 'Centro' },
        ]}
      />
      <Toggle label="Botão de pesquisa" checked={s.showSearchButton} onChange={(v) => set({ showSearchButton: v })} />
      <Toggle label="Botão de visão de tarefas" checked={s.showTaskViewButton} onChange={(v) => set({ showTaskViewButton: v })} />
      <Toggle
        label="Botão para ocultar a barra do Windows"
        checked={s.showTaskbarToggle}
        onChange={(v) => set({ showTaskbarToggle: v })}
      />
      <Toggle
        label="Mostrar porcentagem da bateria"
        checked={s.showBatteryPercent}
        onChange={(v) => set({ showBatteryPercent: v })}
      />
    </>
  )
}

export function ClockSection({ s, set }: P) {
  return (
    <>
      <Toggle label="Formato de 24 horas" checked={s.clock24h} onChange={(v) => set({ clock24h: v })} />
      <Toggle label="Mostrar segundos" checked={s.clockSeconds} onChange={(v) => set({ clockSeconds: v })} />
      <Toggle label="Mostrar a data" checked={s.showDate} onChange={(v) => set({ showDate: v })} />
    </>
  )
}

export function Shortcuts({ s, set }: P) {
  return (
    <>
      <Toggle
        label="Tecla Windows abre o Choc"
        hint="Substitui o menu Iniciar pelo lançador do Choc"
        checked={s.replaceStartMenu}
        onChange={(v) => set({ replaceStartMenu: v })}
      />
      <Toggle label="Win+S abre a busca do Choc" checked={s.replaceSearch} onChange={(v) => set({ replaceSearch: v })} />
      <Toggle
        label="Win+N abre as notificações do Choc"
        hint="O relógio também abre a central do Choc"
        checked={s.replaceNotifications}
        onChange={(v) => set({ replaceNotifications: v })}
      />
      <Toggle
        label="Win+A e os ícones de status abrem o painel do Choc"
        hint="Wi-Fi, volume e bateria na barra abrem as configurações rápidas do Choc"
        checked={s.replaceQuickSettings}
        onChange={(v) => set({ replaceQuickSettings: v })}
      />
      <Toggle
        label="Win+P abre o menu Projetar do Choc"
        checked={s.replaceProjectMenu}
        onChange={(v) => set({ replaceProjectMenu: v })}
      />
      <Toggle
        label="Win+K abre o menu Transmitir do Choc"
        checked={s.replaceCastMenu}
        onChange={(v) => set({ replaceCastMenu: v })}
      />
      <Toggle
        label="Win+V abre a área de transferência do Choc"
        checked={s.replaceClipboard}
        onChange={(v) => set({ replaceClipboard: v })}
      />
      <Toggle
        label="Win+X abre o menu rápido do Choc"
        checked={s.replacePowerMenu}
        onChange={(v) => set({ replacePowerMenu: v })}
      />
      <div className="row">
        <label className="row__label" htmlFor="engine">
          Mecanismo de pesquisa na web
        </label>
        <select
          id="engine"
          className="select"
          value={s.webSearch}
          onChange={(e) => set({ webSearch: e.target.value as Settings['webSearch'] })}
        >
          <option value="google">Google</option>
          <option value="bing">Bing</option>
          <option value="duckduckgo">DuckDuckGo</option>
        </select>
      </div>
    </>
  )
}

const ACCESS_TEXT: Record<NotificationAccess, string> = {
  allowed: 'Acesso permitido. As notificações do Windows aparecem na central do Choc.',
  denied: 'O acesso às notificações foi negado. Permita para ver as notificações na central do Choc.',
  unspecified: 'O Choc ainda não tem permissão para ler suas notificações.',
  unavailable:
    'O pacote do Choc ainda não está registrado no Windows (veja o script de registro em src-tauri/packaging), então o acesso às notificações não está disponível.',
}

export function Notifications() {
  const [access, setAccess] = useState<NotificationAccess>(isTauri ? 'unavailable' : 'allowed')
  useEffect(() => {
    if (isTauri) shell.getNotificationAccess().then(setAccess).catch(console.error)
  }, [])
  return (
    <div className="row row--stack">
      <span className="row__label">Acesso às notificações</span>
      <span className="row__hint">{ACCESS_TEXT[access]}</span>
      {(access === 'unspecified' || access === 'denied') && (
        <div>
          <button
            type="button"
            className="btn btn--accent"
            onClick={() => run(() => shell.requestNotificationAccess().then(setAccess))}
          >
            Permitir acesso
          </button>
        </div>
      )}
    </div>
  )
}

type UpdState =
  | { kind: 'idle' }
  | { kind: 'checking' }
  | { kind: 'latest' }
  | { kind: 'available'; info: UpdateInfo }
  | { kind: 'installing'; pct: number | null }
  | { kind: 'error'; msg: string }

export function About() {
  const [version, setVersion] = useState('0.1.0')
  const [upd, setUpd] = useState<UpdState>({ kind: 'idle' })
  useEffect(() => {
    if (!isTauri) return
    getVersion().then(setVersion).catch(console.error)
    const offs = [
      events.onUpdateAvailable((info) => setUpd((u) => (u.kind === 'installing' ? u : { kind: 'available', info }))),
      events.onUpdateProgress(({ downloaded, total }) =>
        setUpd({ kind: 'installing', pct: total ? Math.round((downloaded / total) * 100) : null }),
      ),
    ]
    return () => offs.forEach((p) => p.then((f) => f()).catch(() => {}))
  }, [])
  const check = () => {
    setUpd({ kind: 'checking' })
    shell
      .checkUpdate()
      .then((info) => setUpd(info ? { kind: 'available', info } : { kind: 'latest' }))
      .catch((e) => setUpd({ kind: 'error', msg: String(e) }))
  }
  const install = () => {
    setUpd({ kind: 'installing', pct: 0 })
    shell.installUpdate().catch((e) => setUpd({ kind: 'error', msg: String(e) }))
  }
  const status =
    upd.kind === 'checking'
      ? 'Procurando atualizações…'
      : upd.kind === 'latest'
        ? 'Você está na versão mais recente.'
        : upd.kind === 'available'
          ? `Versão ${upd.info.version} disponível.`
          : upd.kind === 'installing'
            ? `Baixando${upd.pct != null ? ` ${upd.pct}%` : '…'} O Choc vai fechar e abrir de novo.`
            : upd.kind === 'error'
              ? `Não foi possível atualizar: ${upd.msg}`
              : 'O Choc procura atualizações ao iniciar.'
  return (
    <>
      <div className="row row--stack">
        <span className="row__label">Choc</span>
        <span className="row__hint">Choc {version} · substituto da barra de tarefas do Windows 11</span>
      </div>
      <div className="row row--stack">
        <span className="row__label">Atualizações</span>
        <span className="row__hint">{status}</span>
        {upd.kind === 'available' && upd.info.notes && <span className="row__hint">{upd.info.notes}</span>}
        <div>
          {upd.kind === 'available' ? (
            <button type="button" className="btn" onClick={install}>
              Atualizar agora
            </button>
          ) : (
            <button type="button" className="btn" onClick={check} disabled={upd.kind === 'checking' || upd.kind === 'installing'}>
              Procurar atualizações
            </button>
          )}
        </div>
      </div>
      <div>
        <button type="button" className="btn" onClick={() => run(shell.quit)}>
          Sair do Choc
        </button>
      </div>
    </>
  )
}
