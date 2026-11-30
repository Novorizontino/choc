import { useCallback, useEffect, useRef, useState } from 'react'
import { shell, type NetworkStatus, type WifiNetwork } from '../shell'
import { isTauri, run } from '../util'
import { mockWifi } from '../mock'
import { ChevronLeftIcon, EyeIcon, LockIcon, RefreshIcon, WifiBarsIcon } from '../icons'
import { signalBars } from './useStatus'

interface Props {
  net: NetworkStatus
  onNet: (n: NetworkStatus) => void
  onBack: () => void
}

const errText = (e: unknown) =>
  typeof e === 'string' ? e : e instanceof Error ? e.message : 'Não foi possível conectar a esta rede.'

export function WifiPage({ net, onNet, onBack }: Props) {
  const [networks, setNetworks] = useState<WifiNetwork[]>([])
  const [scanning, setScanning] = useState(net.wifiEnabled)
  const [open, setOpen] = useState<string | null>(null)
  const [password, setPassword] = useState('')
  const [show, setShow] = useState(false)
  const [busy, setBusy] = useState<string | null>(null)
  const [error, setError] = useState<{ ssid: string; text: string } | null>(null)
  const alive = useRef(true)

  const doScan = useCallback(async () => {
    try {
      if (isTauri) {
        const list = await shell.scanWifi()
        if (alive.current) setNetworks(list)
      } else {
        await new Promise((r) => setTimeout(r, 700))
        if (alive.current) setNetworks(mockWifi)
      }
    } catch (e) {
      console.error('[choc]', e)
    } finally {
      if (alive.current) setScanning(false)
    }
  }, [])

  const scan = useCallback(() => {
    setScanning(true)
    return doScan()
  }, [doScan])

  useEffect(() => {
    alive.current = true
    // eslint-disable-next-line react-hooks/set-state-in-effect -- state is only set after the awaited scan
    if (net.wifiEnabled) void doScan()
    return () => {
      alive.current = false
    }
    // scan once when the page opens
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const expand = (n: WifiNetwork) => {
    setError(null)
    setPassword('')
    setShow(false)
    setOpen(open === n.ssid ? null : n.ssid)
  }

  const afterChange = () => {
    if (!isTauri) return
    shell.getNetworkStatus().then(onNet).catch(console.error)
    void scan()
  }

  const connect = async (n: WifiNetwork) => {
    setBusy(n.ssid)
    setError(null)
    try {
      if (isTauri) await shell.connectWifi(n.ssid, n.known || !n.secured ? null : password)
      else await new Promise((r) => setTimeout(r, 900))
      setOpen(null)
      setPassword('')
      if (!isTauri) setNetworks((l) => l.map((x) => ({ ...x, connected: x.ssid === n.ssid, known: x.known || x.ssid === n.ssid })))
      afterChange()
    } catch (e) {
      setError({ ssid: n.ssid, text: errText(e) })
    } finally {
      setBusy(null)
    }
  }

  const disconnect = async (n: WifiNetwork) => {
    setBusy(n.ssid)
    setError(null)
    try {
      if (isTauri) await shell.disconnectWifi()
      if (!isTauri) setNetworks((l) => l.map((x) => ({ ...x, connected: false })))
      setOpen(null)
      afterChange()
    } catch (e) {
      setError({ ssid: n.ssid, text: errText(e) })
    } finally {
      setBusy(null)
    }
  }

  const enable = () => {
    onNet({ ...net, wifiEnabled: true })
    run(() => shell.setWifiEnabled(true))
    window.setTimeout(() => void scan(), 1500)
  }

  return (
    <div className="qpage qpage--sub">
      <header className="qhead">
        <button type="button" className="gbtn qhead__back" aria-label="Voltar" title="Voltar" onClick={onBack} data-autofocus>
          <ChevronLeftIcon />
        </button>
        <h1>Wi-Fi</h1>
        <button
          type="button"
          className="gbtn qhead__act"
          aria-label="Procurar redes"
          title="Procurar redes"
          disabled={scanning || !net.wifiEnabled}
          onClick={() => void scan()}
        >
          <RefreshIcon className={scanning ? 'spin' : undefined} />
        </button>
      </header>

      {!net.wifiEnabled ? (
        <div className="qempty">
          <p>O Wi-Fi está desativado</p>
          <button type="button" className="btn btn--accent" onClick={enable}>
            Ativar Wi-Fi
          </button>
        </div>
      ) : (
        <div className="qlist" role="list" aria-busy={scanning}>
          {scanning && networks.length === 0 && (
            <p className="qempty">
              <span className="spinner" aria-hidden="true" /> Procurando redes...
            </p>
          )}
          {!scanning && networks.length === 0 && <p className="qempty">Nenhuma rede encontrada</p>}
          {networks.map((n) => {
            const expanded = open === n.ssid
            const connecting = busy === n.ssid
            const needsPassword = n.secured && !n.known && !n.connected
            return (
              <div key={n.ssid} className="qnet" data-open={expanded} data-connected={n.connected} role="listitem">
                <button type="button" className="qitem" aria-expanded={expanded} onClick={() => expand(n)}>
                  <WifiBarsIcon bars={signalBars(n.signal)} />
                  <span className="qitem__name">
                    {n.ssid}
                    {n.connected && <span className="qbadge">Conectado</span>}
                  </span>
                  {n.secured && <LockIcon className="qitem__lock" aria-label="Protegida" />}
                </button>

                {expanded && (
                  <form
                    className="qnet__body"
                    onSubmit={(e) => {
                      e.preventDefault()
                      if (n.connected) void disconnect(n)
                      else if (!needsPassword || password) void connect(n)
                    }}
                  >
                    {needsPassword && (
                      <div className="qpass">
                        <input
                          type={show ? 'text' : 'password'}
                          className="qpass__input"
                          placeholder="Senha da rede"
                          aria-label={`Senha de ${n.ssid}`}
                          value={password}
                          autoFocus
                          autoComplete="off"
                          disabled={connecting}
                          onChange={(e) => setPassword(e.target.value)}
                        />
                        <button
                          type="button"
                          className="gbtn qpass__eye"
                          aria-label={show ? 'Ocultar senha' : 'Mostrar senha'}
                          aria-pressed={show}
                          onClick={() => setShow(!show)}
                        >
                          <EyeIcon off={!show} />
                        </button>
                      </div>
                    )}
                    {error?.ssid === n.ssid && (
                      <p className="qerror" role="alert">
                        {error.text}
                      </p>
                    )}
                    <div className="qnet__actions">
                      {n.connected ? (
                        <button type="submit" className="btn" disabled={connecting}>
                          {connecting ? 'Desconectando...' : 'Desconectar'}
                        </button>
                      ) : (
                        <button type="submit" className="btn btn--accent" disabled={connecting || (needsPassword && !password)}>
                          {connecting ? (
                            <>
                              <span className="spinner" aria-hidden="true" /> Conectando...
                            </>
                          ) : (
                            'Conectar'
                          )}
                        </button>
                      )}
                    </div>
                  </form>
                )}
              </div>
            )
          })}
        </div>
      )}

      <button
        type="button"
        className="qlink"
        onClick={() => {
          run(() => shell.launch('ms-settings:network-wifi'))
          run(shell.hideQuickSettings)
        }}
      >
        Configurações de rede
      </button>
    </div>
  )
}
