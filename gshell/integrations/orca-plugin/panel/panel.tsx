// Orca components panel. No build step. All logic lives in src/; this only draws the state.
import {
  atom, Badge, Button, Callout, Card, Heading, plugin, read, Row, set, Stack, Text,
  type PanelContext
} from 'orca'

type Sandbox = {
  id: string
  agent: string | null
  name: string | null
  status: string
  createdAt: number | null
  gshellVersion: string | null
  outdated: boolean
  outdatedReason: string | null
  features: string[]
  linked: boolean
  reason: string | null
  canRestart: boolean
  canStartFresh: boolean
}
type State = {
  service: { supported: boolean; active: boolean; pid: number | null; version: string | null; error?: string }
  busy: string | null
  lastResult: { ok: boolean; unsafe?: boolean; message: string } | null
  pendingResume: { sandboxId: string }[]
  pollSeconds: number
  sandboxes: Sandbox[]
  runningIds: string[]
  outdatedIds: string[]
  resumableOutdatedIds: string[]
  nativeChatRunning: number
  error: string | null
}

const state = atom<State | null>(null)
const failure = atom<string | null>(null)
const confirming = atom<{ action: 'service.stop' | 'service.restart' | 'sandboxes.upgrade'; expected: string[] } | null>(null)

async function refresh(): Promise<void> {
  try {
    set(state, (await plugin.request('state')) as State)
  } catch (error) {
    set(failure, (error as Error).message)
  }
}

async function send(name: string, input?: Record<string, string | string[]>): Promise<void> {
  set(failure, null)
  set(confirming, null)
  try {
    await plugin.request(name, input)
  } catch (error) {
    set(failure, (error as Error).message)
  }
  await refresh()
}

export function setup(ctx: PanelContext): () => void {
  ctx.subscriptions.push(plugin.on('state.changed', () => void refresh()))
  let elapsed = 0
  // The worker is only polled while the panel is visible.
  const timer = setInterval(() => {
    elapsed += 1
    if (read(ctx.visible) && elapsed >= (read(state)?.pollSeconds ?? 5)) {
      elapsed = 0
      void refresh()
    }
  }, 1000)
  void refresh()
  return () => clearInterval(timer)
}

function age(createdAt: number | null): string {
  if (!createdAt) return ''
  const minutes = Math.max(0, Math.floor((Date.now() / 1000 - createdAt) / 60))
  return minutes < 60 ? `up ${minutes}m` : `up ${Math.floor(minutes / 60)}h`
}

export default function Panel() {
  const view = read(state)
  const problem = read(failure)
  const confirm = read(confirming)
  if (!view) return <Text muted>{problem ?? 'Loading'}</Text>
  const { service, lastResult } = view
  const busy = view.busy !== null
  const running = view.sandboxes.filter((s) => s.status === 'running')
  const ask = (action: 'service.stop' | 'service.restart') =>
    set(confirming, { action, expected: view.runningIds })

  return (
    <Stack gap="md">
      <Row justify="between">
        <Heading>gVisor Sandboxes</Heading>
        <Button variant="ghost" icon="refresh" onPress={refresh}>Refresh</Button>
      </Row>
      {view.busy && <Callout tone="accent" title="Working">{view.busy}</Callout>}
      {problem && <Callout tone="danger" title="Error">{problem}</Callout>}
      {view.error && <Callout tone="warning" title="Sandboxes unavailable">{view.error}</Callout>}
      {lastResult && (
        <Callout
          tone={lastResult.ok ? 'success' : 'danger'}
          title={lastResult.unsafe ? 'UNSANDBOXED AGENT MAY BE RUNNING' : lastResult.ok ? 'Done' : 'Failed'}
        >
          {lastResult.message}
        </Callout>
      )}

      <Card title="Service: gshelld">
        {!service.supported ? (
          <Text muted>The service is not supported on this platform.</Text>
        ) : (
          <Stack gap="sm">
            <Row gap="xs">
              <Badge tone={service.active ? 'success' : 'warning'}>{service.active ? 'active' : 'inactive'}</Badge>
              <Text muted>{service.pid ? `pid ${service.pid}` : ''} {service.version ?? ''}</Text>
            </Row>
            {service.error && <Text tone="danger">{service.error}</Text>}
            <Row gap="xs" wrap>
              <Button disabled={busy || service.active} onPress={() => send('service.start')}>Start service</Button>
              <Button variant="outline" disabled={busy || !service.active} onPress={() => send('service.reload')}>Reload policy</Button>
              <Button disabled={busy || !service.active} onPress={() => ask('service.stop')}>Stop service</Button>
              <Button disabled={busy || !service.active} onPress={() => ask('service.restart')}>Restart service</Button>
            </Row>
          </Stack>
        )}
      </Card>

      {view.outdatedIds.length > 0 && !confirm && (
        <Callout tone="warning" title={`${view.outdatedIds.length} outdated sandbox(es)`}>
          <Stack gap="xs">
            <Text size="sm">
              {view.resumableOutdatedIds.length} resumable sandbox(es) can be stopped and resumed on the latest gshell-guest build.
            </Text>
            <Row gap="xs">
              <Button
                disabled={busy}
                onPress={() => set(confirming, { action: 'sandboxes.upgrade', expected: view.outdatedIds })}
              >
                Upgrade outdated
              </Button>
            </Row>
          </Stack>
        </Callout>
      )}

      {confirm && (
        <Callout
          tone="warning"
          title={
            confirm.action === 'service.stop'
              ? 'Stop the service?'
              : confirm.action === 'sandboxes.upgrade'
                ? 'Upgrade outdated sandboxes?'
                : 'Restart the service?'
          }
        >
          <Stack gap="xs">
            <Text>
              {confirm.action === 'sandboxes.upgrade'
                ? `${confirm.expected.length} outdated sandbox(es) found.`
                : `${confirm.expected.length} running sandbox(es) are affected.`}
            </Text>
            {(confirm.action === 'sandboxes.upgrade'
              ? running.filter((s) => confirm.expected.includes(s.id))
              : running
            ).map((s) => (
              <Text key={s.id} size="sm">
                {s.id} {s.agent ?? ''} {s.name ?? ''}
                {confirm.action === 'sandboxes.upgrade'
                  ? s.canRestart
                    ? ' - will stop and resume'
                    : ' - left running (not resumable)'
                  : confirm.action === 'service.restart' && !s.canRestart
                    ? ' - will NOT be resumed'
                    : ''}
              </Text>
            ))}
            {confirm.action !== 'sandboxes.upgrade' && view.nativeChatRunning > 0 && (
              <Text tone="warning">{view.nativeChatRunning} native chat sandbox(es) will lose network access.</Text>
            )}
            <Row gap="xs">
              <Button tone="danger" disabled={busy} onPress={() => send(confirm.action, { expected: confirm.expected })}>
                Confirm
              </Button>
              <Button variant="ghost" onPress={() => set(confirming, null)}>Cancel</Button>
            </Row>
          </Stack>
        </Callout>
      )}

      {view.pendingResume.length > 0 && !busy && (
        <Callout tone="warning" title={`${view.pendingResume.length} session(s) not resumed`}>
          <Row gap="xs">
            <Button onPress={() => send('resume.remaining')}>Resume remaining</Button>
            <Button variant="ghost" onPress={() => send('resume.discard')}>Discard</Button>
          </Row>
        </Callout>
      )}

      {view.sandboxes.length === 0 && <Text muted>No sandboxes.</Text>}
      {view.sandboxes.map((s) => (
        <Card key={s.id} title={`${s.agent ?? 'shell'} ${s.name ?? ''}`}>
          <Stack gap="xs">
            <Row gap="xs">
              <Text muted size="sm">
                {s.id} - {s.status === 'running' ? age(s.createdAt) : s.status}
                {s.status === 'running' && !s.linked ? ` - ${s.reason ?? 'not linked to Orca'}` : ''}
              </Text>
              {s.status === 'running' && s.outdated && <Badge tone="warning">outdated</Badge>}
            </Row>
            {s.status === 'running' && (
              <Row gap="xs" wrap>
                {s.canRestart && (
                  <Button disabled={busy} onPress={() => send('sandbox.restart', { id: s.id })}>Restart</Button>
                )}
                {s.canStartFresh && (
                  <Button disabled={busy} onPress={() => send('sandbox.fresh', { id: s.id })}>Start fresh</Button>
                )}
                <Button tone="danger" variant="outline" disabled={busy} onPress={() => send('sandbox.stop', { id: s.id })}>
                  Stop
                </Button>
                {s.linked && (
                  <Button variant="ghost" onPress={() => send('sandbox.focus', { id: s.id })}>Show terminal</Button>
                )}
              </Row>
            )}
          </Stack>
        </Card>
      ))}

      <Button variant="ghost" disabled={busy} onPress={() => send('clean')}>Clean up stopped</Button>
    </Stack>
  )
}
