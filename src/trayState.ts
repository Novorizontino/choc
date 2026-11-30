import { emit, listen, type UnlistenFn } from '@tauri-apps/api/event'

const EVENT = 'choc-tray-open'

/** The tray flyout tells the bars whether it is open (it hides on blur, so focus = open). */
export const emitTrayOpen = (open: boolean) => emit(EVENT, open).catch(() => {})
export const onTrayOpen = (cb: (open: boolean) => void): Promise<UnlistenFn> =>
  listen<boolean>(EVENT, (e) => cb(e.payload))
