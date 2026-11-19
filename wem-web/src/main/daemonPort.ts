/**
 * daemon 端口：主进程与 vite 配置共用的唯一来源
 *
 * 端口不是本程序的自由选择，它是协议常量，归 wem-rs 的 wem-protocol 所有：
 * - config.rs 的 DEFAULT_PORT = 6809（生产口径，对外文档不变）；
 * - config.rs 的 default_port() 在开发模式下偏移一档 → 6810。开发机上 dev
 *   daemon 和正式安装的 prod daemon 常常同时在跑，错开端口让它们互不误连；
 * - paths.rs 的 is_dev()：WEM_ENV=dev/prod 显式指定优先，否则看编译类型
 *   （debug 编译算开发，release 算生产）；
 * - env.rs 的 resolve_port()：WEM_PORT 覆盖一切。
 *
 * 本文件是上面两条取值规则的镜像（TS 引不到 Rust 常量），改端口时三处要一起改。
 * 更彻底的做法：由 wem-protocol 的 build.rs 生成一份端口产物（常量、甚至整段
 * resolvePort），让编译期盯住这条一致性，前端不再手抄。
 *
 * 「开发还是生产」由调用方给：本程序拉起哪个可执行文件就是哪种构建——开发版跑
 * wem-rs/target/debug（debug 构建 = Rust 侧的开发模式），打包版跑 resources 里的
 * release 构建。WEM_ENV 显式指定时以它为准，因为拉起的 daemon 子进程继承环境
 * 变量、它自己也按 WEM_ENV 判模式。
 */

/** 协议默认端口。必须与 wem-protocol/src/config.rs 的 DEFAULT_PORT 保持一致 */
export const PROTOCOL_DEFAULT_PORT = 6809

/** 开发构建的端口偏移。必须与 config.rs 的 default_port() 保持一致 */
const DEV_PORT_OFFSET = 1

/** daemon 端口：WEM_PORT > WEM_ENV（dev/prod）> 本程序拉起的构建 */
export function resolveDaemonPort(isDevBuild: boolean): number {
  // WEM_PORT 覆盖一切（与 Rust 侧 resolve_port 同规则；解析不出数字就当没设）
  const override = Number.parseInt(process.env['WEM_PORT'] ?? '', 10)
  if (Number.isInteger(override) && override > 0 && override < 65536) return override
  const env = process.env['WEM_ENV']
  const isDev = env === 'dev' ? true : env === 'prod' ? false : isDevBuild
  return PROTOCOL_DEFAULT_PORT + (isDev ? DEV_PORT_OFFSET : 0)
}