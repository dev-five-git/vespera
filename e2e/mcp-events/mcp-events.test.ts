// End-to-end check: `examples/axum-example` as a running server, asked by the
// transport of the MCP TypeScript SDK (the version OpenClaw has) and its webhooks
// verified by the `standardwebhooks` library, the one OpenAI's documentation uses.
// What vespera's own tests sign and read themselves is signed and read by others here.
import { randomBytes } from 'node:crypto'
import { createServer, type IncomingHttpHeaders, type Server } from 'node:http'
import type { AddressInfo } from 'node:net'
import { join } from 'node:path'

import { StreamableHTTPClientTransport } from '@modelcontextprotocol/client'
import { AjvJsonSchemaValidator } from '@modelcontextprotocol/client/validators/ajv'
import { afterAll, beforeAll, describe, expect, it } from 'bun:test'
import { Webhook } from 'standardwebhooks'

const ROOT = join(import.meta.dir, '..', '..')
const REVISION = '2026-07-28'

type Json = Record<string, unknown>
type Got = { headers: IncomingHttpHeaders; raw: string }

const waiting: ((got: Got) => void)[] = []
const arrived: Got[] = []
const statuses: number[] = []
let receiver: Server
let hook: string
let server: ReturnType<typeof Bun.spawn>
let origin: string

/** The next webhook, which has to come soon. */
function next(): Promise<Got> {
  const got = arrived.shift()
  if (got) return Promise.resolve(got)
  return new Promise((resolve, reject) => {
    const late = setTimeout(() => reject(new Error('no webhook came')), 20_000)
    waiting.push((got) => {
      clearTimeout(late)
      resolve(got)
    })
  })
}

async function listen(listener: Server): Promise<number> {
  await new Promise<void>((resolve) => listener.listen(0, '127.0.0.1', resolve))
  return (listener.address() as AddressInfo).port
}

beforeAll(async () => {
  receiver = createServer((request, response) => {
    const chunks: Buffer[] = []
    request.on('data', (chunk: Buffer) => chunks.push(chunk))
    request.on('end', () => {
      const raw = Buffer.concat(chunks).toString('utf8')
      const { type, challenge } = JSON.parse(raw) as Json
      const asked = type === 'verification'
      response.statusCode = asked ? 200 : (statuses.shift() ?? 204)
      response.end(asked ? JSON.stringify({ challenge }) : undefined)
      const got = { headers: request.headers, raw }
      const waiter = waiting.shift()
      if (waiter) waiter(got)
      else arrived.push(got)
    })
  })
  hook = `http://127.0.0.1:${await listen(receiver)}/hook`

  const free = createServer()
  const port = await listen(free)
  await new Promise((resolve) => free.close(resolve))
  origin = `http://127.0.0.1:${port}`
  // A debug build: only that one sends webhooks to this machine.
  server = Bun.spawn(['cargo', 'run', '-p', 'axum-example'], {
    cwd: ROOT,
    env: { ...process.env, PORT: String(port) },
    stdout: 'ignore',
    stderr: 'inherit',
  })
  while (server.exitCode === null) {
    const up = await Bun.fetch(`${origin}/health`).catch(() => null)
    if (up) return
    await Bun.sleep(500)
  }
  throw new Error(`the example ended with ${server.exitCode}`)
}, 1_200_000)

afterAll(() => {
  server?.kill()
  receiver?.close()
})

/** One request as OpenClaw makes it; what the transport sent and what came back. */
async function ask(
  method: string,
  params: Json = {},
): Promise<{ result: Json; headers: Headers }> {
  let sent = new Headers()
  const transport = new StreamableHTTPClientTransport(
    new URL(`${origin}/mcp`),
    {
      requestInit: {
        headers: { authorization: 'Bearer demo-token', 'Mcp-Method': method },
      },
      // Bun's own, whatever the preloads of the front tests put in its place.
      fetch: (url, init) => {
        sent = new Headers(init?.headers)
        return Bun.fetch(String(url), {
          method: init?.method,
          headers: Object.fromEntries(sent.entries()),
          body: init?.body as string,
        })
      },
    },
  )
  transport.setProtocolVersion(REVISION)
  const answer = new Promise<Json>((resolve, reject) => {
    transport.onerror = reject
    transport.onmessage = (message) => {
      if ('result' in message) resolve(message.result as Json)
      else reject(new Error(JSON.stringify(message)))
    }
  })
  await transport.start()
  await transport.send({
    jsonrpc: '2.0',
    id: 1,
    method,
    params: {
      ...params,
      _meta: {
        'io.modelcontextprotocol/protocolVersion': REVISION,
        'io.modelcontextprotocol/clientInfo': { name: 'e2e', version: '1' },
        'io.modelcontextprotocol/clientCapabilities': {},
      },
    },
  })
  const result = await answer
  await transport.close()
  return { result, headers: sent }
}

/** The body, once the library has verified it with `secret`. */
function verified(got: Got, secret: string): Json {
  return new Webhook(secret).verify(
    got.raw,
    got.headers as Record<string, string>,
  ) as Json
}

const secret = () => `whsec_${randomBytes(32).toString('base64')}`

async function createUser(name: string) {
  const response = await Bun.fetch(`${origin}/users`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ name, email: 'a@example.com' }),
  })
  expect(response.status).toBe(200)
}

describe('MCP events of examples/axum-example', () => {
  it('tells a client from events/subscribe to events/unsubscribe', async () => {
    const about = (await ask('server/discover')).result
    expect(about.supportedVersions).toContain(REVISION)
    expect(about.capabilities).toMatchObject({
      events: {},
      extensions: { 'io.modelcontextprotocol/events': {} },
    })
    const [event] = (await ask('events/list')).result.events as Json[]
    expect(event).toMatchObject({ name: 'user.created', delivery: ['webhook'] })

    const key = secret()
    const wish = {
      name: 'user.created',
      arguments: { nameStartsWith: 'A' },
      delivery: { mode: 'webhook', url: hook, secret: key },
      cursor: null,
      ttlMs: 3_600_000,
    }
    const { result: granted, headers } = await ask('events/subscribe', wish)
    // The specification asks for this header, and this SDK does not send it: why the
    // server answers a request without it. Once this fails, that can be looked at again.
    expect(headers.get('mcp-method')).toBe('events/subscribe')
    expect(headers.has('mcp-name')).toBe(false)
    expect(granted).toMatchObject({ cursor: null, truncated: false })
    expect(Date.parse(granted.refreshBefore as string)).toBeGreaterThan(
      Date.now(),
    )
    const question = await next()
    expect(question.headers['x-mcp-subscription-id']).toBe(granted.id as string)
    expect(verified(question, key).type).toBe('verification')

    await createUser('Bob')
    await createUser('Alice')
    const told = await next()
    const body = verified(told, key)
    expect(body).toMatchObject({
      name: 'user.created',
      data: { userId: 100, name: 'Alice' },
      cursor: null,
    })
    const validate = new AjvJsonSchemaValidator().getValidator(
      event.payloadSchema as Parameters<
        AjvJsonSchemaValidator['getValidator']
      >[0],
    )
    expect(validate(body.data).valid).toBe(true)
    expect(() => verified(told, secret())).toThrow()
    expect(() => verified({ ...told, raw: `${told.raw} ` }, key)).toThrow()

    // The second attempt, five seconds later, is the same message.
    statuses.push(500)
    await createUser('Anna')
    const [failed, again] = [await next(), await next()]
    expect(verified(again, key)).toEqual(verified(failed, key))
    expect(again.headers['webhook-id']).toBe(failed.headers['webhook-id'])

    // While a secret is replaced, a receiver may know either.
    const fresh = secret()
    const renewed = await ask('events/subscribe', {
      ...wish,
      delivery: { ...wish.delivery, secret: fresh },
    })
    expect(renewed.result.id).toBe(granted.id)
    await createUser('Amy')
    const both = await next()
    expect(verified(both, key)).toEqual(verified(both, fresh))

    await ask('events/unsubscribe', wish)
    await createUser('Abel')
    await Bun.sleep(1000)
    expect(arrived).toEqual([])
  }, 60_000)
})
