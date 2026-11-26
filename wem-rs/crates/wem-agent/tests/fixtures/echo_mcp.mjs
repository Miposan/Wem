// 测试用的最小 MCP server：走 stdio 的 JSON-RPC，默认只声明 tools。
// 被 crates/wem-agent/src/agent/tools/layer/mcp.rs 的真实链路用例当作子进程启动。
//
// 参数：
// --v2             工具说明里出现 v2（用来判断「按新配置重连」是否生效）
// --resources      再声明 resources 与 prompts 两个能力面，并实现对应方法
// --pages=N        tools/list 与 resources/list 各分 N 页（默认 1 页）
// --endless        resources/list 永远回 nextCursor（演一个翻不到底的 server）
// --notify=<面>    echo 工具被调用时换一份清单，并推一条
//                  notifications/<面>/list_changed（面：resources | prompts）
// --hang=<方法>    对该方法永不应答（--hang=all 全不答），演「接受连接但不回话」
import readline from 'node:readline';

const args = process.argv.slice(2);
const has = (flag) => args.includes(flag);
const option = (name) => {
  const prefix = `${name}=`;
  return args.find((arg) => arg.startsWith(prefix))?.slice(prefix.length);
};

const RESOURCES = has('--resources');
const PAGES = Math.max(1, Number(option('--pages') ?? 1));
const ENDLESS = has('--endless');
const NOTIFY = option('--notify');
const HANG = option('--hang') ?? '';
// 推送过清单变化通知之后，工具说明换成新的一份：用例据此判断刷新读到了新清单
let bumped = false;

function send(message) {
  process.stdout.write(`${JSON.stringify(message)}\n`);
}

function reply(id, result) {
  send({ jsonrpc: '2.0', id, result });
}

function toolDescription() {
  const base = has('--v2') ? 'v2：把传入的文字原样回话' : 'v1：把传入的文字原样回话';
  return bumped ? `${base}（清单已刷新）` : base;
}

// 一页一个工具；只有一页时仍叫 echo（其余用例按这个名字找它）
function toolPage(page) {
  return [
    {
      name: PAGES === 1 ? 'echo' : `echo-${page + 1}`,
      description: toolDescription(),
      inputSchema: {
        type: 'object',
        properties: { text: { type: 'string' } },
        required: ['text'],
      },
    },
  ];
}

function resourcePage(page) {
  const resources = [
    {
      uri: `wem://doc/${page + 1}`,
      name: `doc-${page + 1}`,
      mimeType: 'text/plain',
      description: `第 ${page + 1} 页的文档`,
    },
  ];
  const more = ENDLESS || page + 1 < PAGES;
  return more ? { resources, nextCursor: String(page + 1) } : { resources };
}

// cursor 就是页码：没给 cursor 是第一页
const pageOf = (params) => (params?.cursor ? Number(params.cursor) : 0);

const methods = {
  initialize: (params) => ({
    // 协议版本原样回给客户端：客户端一定支持自己提出的那一版
    protocolVersion: params?.protocolVersion ?? '2025-06-18',
    capabilities: {
      tools: {},
      ...(RESOURCES ? { resources: { listChanged: true }, prompts: { listChanged: true } } : {}),
    },
    serverInfo: { name: 'echo', version: '0.0.0' },
  }),
  'tools/list': (params) => {
    const page = pageOf(params);
    const result = { tools: toolPage(page) };
    if (PAGES > 1 && page + 1 < PAGES) result.nextCursor = String(page + 1);
    return result;
  },
  'tools/call': (params) => {
    if (NOTIFY) {
      bumped = true;
      send({ jsonrpc: '2.0', method: `notifications/${NOTIFY}/list_changed` });
    }
    return { content: [{ type: 'text', text: params?.arguments?.text ?? '' }] };
  },
  'resources/list': (params) => resourcePage(pageOf(params)),
  'resources/templates/list': () => ({
    resourceTemplates: [
      {
        uriTemplate: 'wem://doc/{id}',
        name: 'doc',
        description: '按 id 取一份文档',
        mimeType: 'text/plain',
      },
    ],
  }),
  'resources/read': (params) => {
    const uri = params?.uri ?? '';
    if (uri === 'wem://blob') {
      return {
        contents: [
          {
            uri,
            mimeType: 'application/octet-stream',
            blob: Buffer.from('二进制载荷').toString('base64'),
          },
        ],
      };
    }
    return { contents: [{ uri, mimeType: 'text/plain', text: `文档内容：${uri}` }] };
  },
  'prompts/list': () => ({
    prompts: [
      {
        name: 'review',
        description: '审阅一段代码',
        arguments: [{ name: 'code', description: '要审阅的代码', required: true }],
      },
      { name: 'daily', description: '没有参数的提示' },
    ],
  }),
  'prompts/get': (params) => ({
    description: '审阅一段代码',
    messages: [
      {
        role: 'user',
        content: { type: 'text', text: `请审阅：${params?.arguments?.code ?? '（没给参数）'}` },
      },
    ],
  }),
};

const lines = readline.createInterface({ input: process.stdin });
for await (const line of lines) {
  if (!line.trim()) continue;
  let message;
  try {
    message = JSON.parse(line);
  } catch {
    send({ jsonrpc: '2.0', id: null, error: { code: -32700, message: 'Parse error' } });
    continue;
  }
  // 装死：读得进请求，就是不回话
  if (HANG === 'all' || HANG === message.method) continue;
  // 通知没有回复
  if (message.id === undefined) continue;
  const face = message.method.startsWith('resources/') || message.method.startsWith('prompts/');
  const handle = methods[message.method];
  // 没声明的能力面当作没实现：客户端真去调了就是 bug，别让它悄悄成功
  if (!handle || (face && !RESOURCES)) {
    send({
      jsonrpc: '2.0',
      id: message.id,
      error: { code: -32601, message: `Method not found: ${message.method}` },
    });
    continue;
  }
  reply(message.id, handle(message.params));
}
// stdin 关闭即结束：客户端退出后不给测试留子进程
