import { shell, type AudioDevice } from '../shell'
import { run } from '../util'
import { ChevronLeftIcon } from '../icons'

interface Props {
  devices: AudioDevice[]
  onDevices: (d: AudioDevice[]) => void
  onBack: () => void
}

/** Output device picker: radio list, live through audio-devices-changed. */
export function AudioPage({ devices, onDevices, onBack }: Props) {
  const pick = (id: string) => {
    onDevices(devices.map((d) => ({ ...d, isDefault: d.id === id })))
    run(() => shell.setDefaultAudioDevice(id))
  }

  return (
    <div className="qpage qpage--sub">
      <header className="qhead">
        <button type="button" className="gbtn qhead__back" aria-label="Voltar" title="Voltar" onClick={onBack} data-autofocus>
          <ChevronLeftIcon />
        </button>
        <h1>Saída de áudio</h1>
      </header>

      <div className="qlist" role="radiogroup" aria-label="Dispositivo de saída de áudio">
        {devices.length === 0 && <p className="qempty">Nenhum dispositivo de saída encontrado</p>}
        {devices.map((d) => (
          <button
            key={d.id}
            type="button"
            role="radio"
            aria-checked={d.isDefault}
            className="qitem qitem--radio"
            onClick={() => pick(d.id)}
          >
            <span className="qradio" aria-hidden="true" />
            <span className="qitem__name">{d.name}</span>
          </button>
        ))}
      </div>

      <button
        type="button"
        className="qlink"
        onClick={() => {
          run(() => shell.launch('ms-settings:sound'))
          run(shell.hideQuickSettings)
        }}
      >
        Configurações de som
      </button>
    </div>
  )
}
