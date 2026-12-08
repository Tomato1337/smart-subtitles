import { memo, useMemo } from 'react'
import ReactMarkdown, { type Components } from 'react-markdown'
import remarkBreaks from 'remark-breaks'
import remarkGfm from 'remark-gfm'
import { Button, Dialog, Icon, IconButton, Presence, Spinner, StatusChip, toast } from '@tomato1337/m3e-react'
import { notify } from '@/common/api/notify'
import { api, errorText } from '@/common/api/tauri'
import type { UpdateInfo, UpdateState } from '@/common/types/ipc'
import { formatBytes } from '@/common/utilities/bytes'
import { useSessionStore } from '@/modules/Session'
import {
  downloadPackageLabel,
  downloadPercent,
  extractUpdateInfo,
  formatReleaseDate,
  isSafeExternalUrl,
  isUpdateBusy,
  packageKindDescription,
} from '../lib/format'
import { useUpdateStore } from '../store/updateStore'

function openExternalUrl(url: string) {
  api.openUrl(url).catch((e) => notify('error', errorText(e)))
}

function copyInstallCommand(cmd: string) {
  navigator.clipboard.writeText(cmd).then(
    () => toast('Команда скопирована'),
    () => notify('warn', 'Не удалось скопировать — выделите команду вручную'),
  )
}

const ReleaseNotes = memo(function ReleaseNotes({ notes }: { notes: string }) {
  const components = useMemo<Components>(
    () => ({
      h1: ({ children }) => <h3 className="type-title-medium type-emph mb-2 mt-3 first:mt-0">{children}</h3>,
      h2: ({ children }) => <h3 className="type-title-medium type-emph mb-2 mt-3 first:mt-0">{children}</h3>,
      h3: ({ children }) => <h4 className="type-title-small mb-1.5 mt-3 first:mt-0">{children}</h4>,
      h4: ({ children }) => <h4 className="type-title-small mb-1.5 mt-3 first:mt-0">{children}</h4>,
      p: ({ children }) => <p className="mb-2 last:mb-0">{children}</p>,
      ul: ({ children }) => <ul className="mb-2 list-disc space-y-1 pl-5 last:mb-0">{children}</ul>,
      ol: ({ children }) => <ol className="mb-2 list-decimal space-y-1 pl-5 last:mb-0">{children}</ol>,
      li: ({ children }) => <li className="pl-0.5">{children}</li>,
      strong: ({ children }) => <strong className="font-semibold text-[var(--md-sys-color-on-surface)]">{children}</strong>,
      blockquote: ({ children }) => (
        <blockquote className="mb-2 border-l-2 border-[var(--md-sys-color-primary)] pl-3 text-[var(--md-sys-color-on-surface-variant)] last:mb-0 [&>p]:mb-1">
          {children}
        </blockquote>
      ),
      hr: () => <hr className="my-3 border-[var(--md-sys-color-outline-variant)]" />,
      img: () => null,
      code: ({ children, className }) =>
        className ? (
          <code className={`${className} block`}>{children}</code>
        ) : (
          <code className="rounded-[var(--md-sys-shape-corner-extra-small)] bg-[var(--md-sys-color-surface-container-highest)] px-1 py-0.5 font-mono text-[0.92em]">
            {children}
          </code>
        ),
      pre: ({ children }) => (
        <pre className="stats-scroll mb-2 overflow-x-auto rounded-[var(--md-sys-shape-corner-small)] bg-[var(--md-sys-color-surface-container-lowest)] p-2.5 font-mono text-[0.92em] last:mb-0">
          {children}
        </pre>
      ),
      table: ({ children }) => (
        <div className="mb-2 overflow-x-auto last:mb-0">
          <table className="w-full border-collapse text-left">{children}</table>
        </div>
      ),
      th: ({ children }) => (
        <th className="border-b border-[var(--md-sys-color-outline-variant)] px-2 py-1 font-semibold text-[var(--md-sys-color-on-surface-variant)]">
          {children}
        </th>
      ),
      td: ({ children }) => <td className="border-t border-[var(--md-sys-color-outline-variant)] px-2 py-1 align-top">{children}</td>,
      a: ({ href, children }) => {
        // Never navigate the app webview: open only https:// links in the OS browser.
        if (isSafeExternalUrl(href)) {
          return (
            <button
              type="button"
              title={href}
              data-external-href={href}
              onClick={() => openExternalUrl(href)}
              className="inline text-left text-[var(--md-sys-color-primary)] underline decoration-[var(--md-sys-color-primary)]/60 underline-offset-2 hover:decoration-[var(--md-sys-color-primary)]"
            >
              {children}
            </button>
          )
        }
        return <span className="underline decoration-dotted">{children}</span>
      },
    }),
    [],
  )

  const trimmed = notes.trim()
  return (
    <div className="stats-scroll max-h-[min(280px,28vh)] overflow-y-auto overscroll-contain rounded-[var(--md-sys-shape-corner-large)] bg-[var(--md-sys-color-surface-container)] px-4 py-3 text-[var(--md-sys-color-on-surface)]">
      {trimmed ? (
        <div className="type-body-medium">
          <ReactMarkdown remarkPlugins={[remarkGfm, remarkBreaks]} components={components}>
            {trimmed}
          </ReactMarkdown>
        </div>
      ) : (
        <p className="type-body-medium text-[var(--md-sys-color-on-surface-variant)]">
          Описание изменений доступно на странице релиза GitHub.
        </p>
      )}
    </div>
  )
})

function UpdateDialogContent({
  state,
  hasActiveSession,
  onClose,
  onCheck,
  onInstall,
  onSkip,
}: {
  state: UpdateState
  hasActiveSession: boolean
  onClose: () => void
  onCheck: () => void
  onInstall: () => void
  onSkip: (version: string) => void
}) {
  const busy = isUpdateBusy(state)
  const update: UpdateInfo | null = extractUpdateInfo(state)
  const formattedDate = update ? formatReleaseDate(update.pubDate) : null

  return (
    <Dialog
      dismissible={!busy}
      onClose={busy ? () => {} : onClose}
      aria-labelledby="update-dialog-title"
      className="stats-scroll max-h-[90vh] w-[580px] max-w-[95vw] p-0"
      style={{ userSelect: 'text' }}
    >
      <div className="flex shrink-0 items-start justify-between gap-3 px-6 pt-5 pb-3">
        <div className="flex min-w-0 flex-1 flex-col gap-2">
          <h2 id="update-dialog-title" className="type-headline-small">
            Обновление Smart Subtitles
          </h2>
          {update && (
            <div className="flex flex-wrap items-center gap-2">
              <StatusChip tone="primary" size="md" icon="system_update">
                v{update.currentVersion} → v{update.version}
              </StatusChip>
              {update.skipped && (
                <StatusChip tone="neutral" size="sm">
                  Версия пропущена
                </StatusChip>
              )}
              {formattedDate && (
                <span className="type-body-small text-[var(--md-sys-color-on-surface-variant)]">{formattedDate}</span>
              )}
            </div>
          )}
        </div>
        {!busy && <IconButton icon="close" label="Закрыть" onClick={onClose} />}
      </div>

      <div className="flex flex-col gap-4 px-6 pb-6">
        {state.status === 'checking' && (
          <div className="flex items-center gap-3 rounded-[var(--md-sys-shape-corner-large)] bg-[var(--md-sys-color-surface-container)] p-4">
            <Spinner size={24} width={3} label="Проверяю обновления" />
            <span className="type-body-medium">Проверяю новые релизы на GitHub…</span>
          </div>
        )}

        {state.status === 'upToDate' && (
          <div className="flex items-center gap-3 rounded-[var(--md-sys-shape-corner-large)] bg-[var(--md-sys-color-surface-container)] p-4">
            <Icon name="check_circle" size={24} className="shrink-0 text-[var(--app-success)]" />
            <span className="type-body-medium">Установлена последняя версия v{state.currentVersion}.</span>
          </div>
        )}

        {state.status === 'idle' && (
          <div className="flex items-center gap-3 rounded-[var(--md-sys-shape-corner-large)] bg-[var(--md-sys-color-surface-container)] p-4">
            <Icon name="system_update" size={24} className="shrink-0 text-[var(--md-sys-color-on-surface-variant)]" />
            <span className="type-body-medium">Текущая версия v{state.currentVersion}.</span>
          </div>
        )}

        {state.status === 'error' && (
          <div
            role="alert"
            className="flex items-start gap-3 rounded-[var(--md-sys-shape-corner-large)] bg-[var(--md-sys-color-error-container)] p-4 text-[var(--md-sys-color-on-error-container)]"
          >
            <Icon name="error" size={22} className="mt-0.5 shrink-0" />
            <div className="min-w-0 flex-1">
              <div className="type-title-small type-emph">Не удалось выполнить обновление</div>
              <p className="type-body-medium mt-0.5 wrap-anywhere opacity-95">{state.message}</p>
            </div>
          </div>
        )}

        {update && state.status !== 'error' && <ReleaseNotes notes={update.notes} />}

        {update && state.status !== 'error' && update.mode === 'selfUpdate' && (
          <div className="flex flex-col gap-3">
            {state.status === 'downloading' && (() => {
              const pct = downloadPercent(state.downloaded, state.total)
              return (
                <div className="flex flex-col gap-2 rounded-[var(--md-sys-shape-corner-large)] bg-[var(--md-sys-color-surface-container)] p-4">
                  <div className="flex items-center justify-between gap-3">
                    <span className="type-title-small type-emph flex items-center gap-2">
                      {pct === null && <Spinner size={16} width={2} />}
                      Загружаю обновление…
                    </span>
                    <span className="type-body-small tabular-nums text-[var(--md-sys-color-on-surface-variant)]">
                      {pct !== null && state.total !== null
                        ? `${formatBytes(state.downloaded)} / ${formatBytes(state.total)} · ${pct}%`
                        : formatBytes(state.downloaded)}
                    </span>
                  </div>
                  <div
                    role="progressbar"
                    aria-label="Загрузка обновления"
                    aria-valuemin={0}
                    aria-valuemax={100}
                    aria-valuenow={pct ?? undefined}
                    className="h-2.5 w-full overflow-hidden rounded-full bg-[var(--md-sys-color-surface-container-highest)]"
                  >
                    {pct !== null ? (
                      <div
                        className="h-full rounded-full bg-[var(--md-sys-color-primary)] transition-[width] duration-200 motion-reduce:transition-none"
                        style={{ width: `${pct}%` }}
                      />
                    ) : (
                      <div className="h-full w-2/5 animate-pulse rounded-full bg-[var(--md-sys-color-primary)] motion-reduce:animate-none" />
                    )}
                  </div>
                </div>
              )
            })()}

            {state.status === 'installing' && (
              <div className="flex items-center gap-3 rounded-[var(--md-sys-shape-corner-large)] bg-[var(--md-sys-color-surface-container)] p-4">
                <Spinner size={24} width={3} label="Устанавливаю обновление" />
                <span className="type-body-medium">Устанавливаю обновление и перезапускаю…</span>
              </div>
            )}

            {state.status === 'available' && (
              <div className="flex flex-col gap-1 text-[var(--md-sys-color-on-surface-variant)]">
                <p className="type-body-small">После установки приложение перезапустится.</p>
                {hasActiveSession && (
                  <p className="type-body-small flex items-center gap-1.5 text-[var(--app-warning)]">
                    <Icon name="warning" size={16} className="shrink-0" />
                    <span>Текущее воспроизведение будет остановлено.</span>
                  </p>
                )}
              </div>
            )}
          </div>
        )}

        {update && state.status !== 'error' && update.mode === 'externalPackage' && (
          <div className="flex flex-col gap-3 rounded-[var(--md-sys-shape-corner-large)] bg-[var(--md-sys-color-surface-container)] p-4">
            <p className="type-body-medium text-[var(--md-sys-color-on-surface)]">
              {packageKindDescription(update.packageKind)}
            </p>
            {update.installCommand && (
              <div className="flex flex-wrap items-center gap-2">
                <pre className="stats-scroll min-w-0 flex-1 overflow-x-auto rounded-[var(--md-sys-shape-corner-medium)] bg-[var(--md-sys-color-surface-container-lowest)] px-3.5 py-2.5 font-mono text-[0.875rem] text-[var(--md-sys-color-on-surface)]">
                  <code className="select-all whitespace-pre">{update.installCommand}</code>
                </pre>
                <Button
                  variant="tonal"
                  size="sm"
                  icon="content_copy"
                  onClick={() => copyInstallCommand(update.installCommand!)}
                >
                  Скопировать
                </Button>
              </div>
            )}
          </div>
        )}

        <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
          <div className="flex flex-wrap items-center gap-2">
            {update && state.status !== 'error' && !update.skipped && (
              <Button variant="text" size="sm" disabled={busy} onClick={() => onSkip(update.version)}>
                Пропустить версию
              </Button>
            )}
            {update && (
              <Button variant="outlined" size="sm" icon="open_in_new" onClick={() => openExternalUrl(update.releaseUrl)}>
                Открыть на GitHub
              </Button>
            )}
          </div>

          <div className="ml-auto flex flex-wrap items-center gap-2">
            {state.status === 'error' ? (
              <>
                <Button variant="text" size="sm" data-autofocus="" onClick={onClose}>
                  Закрыть
                </Button>
                <Button
                  variant="filled"
                  size="sm"
                  icon="refresh"
                  onClick={state.mode === 'selfUpdate' && state.update ? onInstall : onCheck}
                >
                  Повторить
                </Button>
              </>
            ) : update && update.mode === 'selfUpdate' ? (
              <>
                <Button variant="text" size="sm" data-autofocus="" disabled={busy} onClick={onClose}>
                  Позже
                </Button>
                <Button variant="filled" size="sm" icon="download" disabled={busy} onClick={onInstall}>
                  Установить и перезапустить
                </Button>
              </>
            ) : update && update.mode === 'externalPackage' ? (
              <>
                <Button variant="text" size="sm" data-autofocus="" onClick={onClose}>
                  Позже
                </Button>
                {update.downloadUrl && (
                  <Button
                    variant="filled"
                    size="sm"
                    icon="download"
                    onClick={() => openExternalUrl(update.downloadUrl!)}
                  >
                    {downloadPackageLabel(update.packageKind)}
                  </Button>
                )}
              </>
            ) : (
              <>
                {state.status === 'idle' && (
                  <Button variant="tonal" size="sm" icon="refresh" onClick={onCheck}>
                    Проверить обновления
                  </Button>
                )}
                <Button variant="text" size="sm" data-autofocus="" onClick={onClose}>
                  Закрыть
                </Button>
              </>
            )}
          </div>
        </div>
      </div>
    </Dialog>
  )
}

/** Root-level update modal: renders inside `<Presence>` so opening and closing animate cleanly. */
export function UpdateDialog() {
  const state = useUpdateStore((s) => s.state)
  const dialogOpen = useUpdateStore((s) => s.dialogOpen)
  const closeDialog = useUpdateStore((s) => s.closeDialog)
  const check = useUpdateStore((s) => s.check)
  const install = useUpdateStore((s) => s.install)
  const skip = useUpdateStore((s) => s.skip)
  const hasActiveSession = useSessionStore((s) => s.session !== null)

  return (
    <Presence>
      {dialogOpen && state && (
        <UpdateDialogContent
          state={state}
          hasActiveSession={hasActiveSession}
          onClose={closeDialog}
          onCheck={() => void check(false)}
          onInstall={() => void install()}
          onSkip={(version) => void skip(version)}
        />
      )}
    </Presence>
  )
}
