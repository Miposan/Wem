// 测试用的最小 MCP server：走 stdio 的 JSON-RPC，只回答握手和工具清单。
// 被 crates/wem-agent/src/agent/tools/mcp.rs 的真实链路用例当作子进程启动。
// 带上 --v2 参数时工具说明里出现 v2，用例据此判断「按新配置重连」是否生效。
import readline from 'node:readline';

const TOOL_DESCRIPTION = process.argv.includes('--v2')
  ? 'v2：把传入的文字原样回话'
  : 'v1：把传入的文字原样回话';

function send(message) {
  process.stdout.write(`${JSON.stringify(message)}\n`);
}

function reply(id, result) {
  send({ jsonrpc: '2.0', id, result });
}

const methods = {
  initialize: (params) => ({
    // 协议版本原样回给客户端：客户端一定支持自己提出的那一版
    protocolVersion: params?.protocolVersion ?? '2025-06-18',
    capabilities: { tools: {} },
    serverInfo: { name: 'echo', version: '0.0.0' },
  }),
  'tools/list': () => ({
    tools: [
      {
        name: 'echo',
        description: TOOL_DESCRIPTION,
        inputSchema: {
          type: 'object',
          properties: { text: { type: 'string' } },
          required: ['text'],
        },
      },
    ],
  }),
  'tools/call': (params) => ({
    content: [{ type: 'text', text: params?.arguments?.text ?? '' }],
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
  // 通知没有回复
  if (message.id === undefined) continue;
  const handle = methods[message.method];
  if (!handle) {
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
