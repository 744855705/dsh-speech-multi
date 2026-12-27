/**
 * DSH-side adapter over one native provider backend.
 *
 * DeepSeek Harness still sees a normal `SpeechProvider` with preparation state and transcription.
 * The adapter holds no worker or model server: preparation and transcription are requests to the
 * native `dsh-speech-engine` backend, which every client of that provider shares.
 */
import type { Context } from '@deepseek-ai/cordis'
import { execFile } from 'node:child_process'
import type {
  SpeechInput,
  SpeechPreparation,
  SpeechPreparationOptions,
  SpeechPreparationState,
  SpeechPreparationStep,
  SpeechProviderInfo,
  Transcript,
} from '@deepseek-ai/dsh-experimental-speech-to-text/types'
import type { Config } from '../config.ts'
import { resolveEngineBinary } from '../engine/binary.ts'
import { EngineClient } from '../engine/client.ts'

/** One provider descriptor as serialized by the native engine catalog. */
export interface ProviderDescriptor {
  readonly id: string
  readonly kind: 'onnx' | 'gpu' | 'mimo' | 'xasr'
  readonly runtime: string
  readonly device: string
  readonly hidden: boolean
  readonly displayName: string
  readonly languages: readonly string[]
  readonly expectedMemoryBytes: number
  readonly requiredBytes?: number | undefined
  readonly model?: { readonly family?: string | undefined } | undefined
  readonly gpuSpec?: unknown
  readonly mimoSpec?: unknown
  readonly xasrSpec?: unknown
}

/** A visible provider together with the host facts behind its visibility. */
export interface ResolvedProvider {
  readonly descriptor: ProviderDescriptor
  readonly info: SpeechProviderInfo
  readonly device?: { readonly backend?: string; readonly name?: string; readonly vramBytes?: number } | undefined
  readonly capabilities?: unknown
}

/** The provider set the engine resolved for this host. */
export interface VisibleProviders {
  readonly all: readonly ResolvedProvider[]
  readonly byId: ReadonlyMap<string, ResolvedProvider>
  readonly defaultImeProviderId?: string | undefined
  readonly tier: string
  readonly maxRecordingSeconds: number
}

interface LocalPreparationState {
  readonly phase: string
  readonly step?: string | undefined
  readonly steps?: readonly SpeechPreparationStep[] | undefined
  readonly startedAt?: number | undefined
  readonly message?: string | undefined
}

function initialSteps(descriptor: ProviderDescriptor): SpeechPreparationStep[] {
  if (descriptor.kind === 'mimo' || descriptor.kind === 'xasr') return []
  return (['check', 'model', 'verify', 'load'] as const).map((kind) => ({ kind, status: kind === 'check' ? 'complete' : 'pending' }))
}

/** Terms worth biasing, grouped the way a person would look for them. */
const BUILTIN_HOTWORDS: readonly string[] = [
  '执行', '确认', '取消', '继续', '停止', '重试', '推送', '提交', '回滚', '部署', '编译', '构建',
  '运行', '测试', '检查', '修复', '修改', '删除', '添加', '更新', '生成', '总结', '汇报', '记录',
  '分析', '解释', '对比', '列出', '打开', '关闭', '重启', '安装', '卸载', '保存', '导出', '搜索',
  '查看', '优化', '重构', '完成', 'commit', 'merge', 'rebase', 'branch', 'stash', 'tag', 'diff', 'fork',
  'cherry-pick', 'pull request', '链接', '依赖', '快照', '缓存', '打包', '产物', '中间件', '版本号', '包名', '包管理',
  '作用域', '遍历', 'Docker', 'Kubernetes', 'Pod', '容器', '镜像', '编排', '灰度', '蓝绿部署', '集群', '节点',
  '网关', '负载均衡', 'Redis', 'PostgreSQL', 'MySQL', 'MongoDB', 'Kafka', '消息队列', '索引', '事务', '分库分表', '慢查询',
  '幂等', '主从', '大模型', '推理', '训练', '微调', '量化', '蒸馏', '提示词', '上下文', '上下文窗口', '向量',
  '嵌入', '检索增强', '智能体', '幻觉', '对齐', '数据集', '显存', '吞吐', '延迟', '参数量', '注意力', '分词器',
  'benchmark', '单元测试', '集成测试', '压测', '回归', '埋点', '告警', '日志', '堆栈', '超时', '并发', '线程池',
  '死锁', '降级', '熔断', 'CLI', 'API', 'SDK', 'JSON', 'YAML', 'HTTP', 'REST', 'gRPC', 'WebSocket',
  '前端', '后端', '接口', '序列化', 'worktree', 'reflog', 'force push', 'squash', 'cherry pick', 'code review', 'PR', 'MR',
  '冲突解决', '预提交钩子', 'monorepo', '语义化版本', '依赖注入', '循环依赖', '依赖树', '锁文件', '预编译', '增量构建', '构建缓存', '交叉编译',
  '静态链接', '动态链接', '符号表', '热更新', 'containerd', 'Helm', 'Istio', 'Envoy', '服务网格', '边车', '命名空间', 'ConfigMap',
  'Secret', '就绪探针', '存活探针', '滚动更新', '资源配额', '水平扩容', '垂直扩容', '污点', '亲和性', 'Operator', '执行计划', '联合索引',
  '覆盖索引', '回表', '聚簇索引', '事务隔离', '幻读', '间隙锁', '行锁', '表锁', '主从复制', '读写分离', '分片键', '连接池',
  '最大连接数', '慢日志', 'B+树', 'MVCC', 'WAL', 'binlog', 'redolog', '数据倾斜', 'RocketMQ', 'RabbitMQ', 'Pulsar', '生产者',
  '消费者', '分区', '副本', '消费位点', '消息积压', '死信队列', '重复消费', '顺序消息', '削峰填谷', 'Redis 集群', '哨兵', '缓存穿透',
  '缓存击穿', '缓存雪崩', '淘汰策略', '持久化', '倒排索引', 'Elasticsearch', '分词', '聚合查询', '一致性哈希', 'RESTful', 'OpenAPI', '幂等性',
  '退避', '限流', '令牌桶', '漏桶', '滑动窗口', '长连接', '心跳', '握手', 'TLS', 'mTLS', 'HTTP2', 'Protobuf',
  'multipart', '回压', '链路追踪', '调用链', 'Span', '采样率', '分位数', '长尾延迟', '毛刺', '抖动', '看板', '告警规则',
  '抑制', '值班', '复盘', '根因分析', 'Prometheus', 'Grafana', 'OpenTelemetry', '结构化日志', '日志级别', '上下文切换', '缺页', '内存碎片',
  '垃圾回收', 'GC 停顿', '协程', '无锁', '自旋锁', '乐观锁', '悲观锁', '崩溃', '内存泄漏', '句柄泄漏', '火焰图', '热点代码',
  '压测基线', '容量评估', '水位', '混沌工程', '推理框架', '推理服务', '上下文长度', '提示词工程', '少样本', '零样本', '思维链', '温度参数',
  'beam search', 'token', 'tokenizer', '嵌入模型', '向量数据库', 'RAG', 'rerank', 'LoRA', 'SFT', 'RLHF', 'KV 缓存', '量化感知训练',
  '多模态', '语音识别', '转写', 'Agent', 'subAgent', 'MCP', '工具调用', '函数调用', '工作流', '任务分解', '上下文管理', '结构化输出',
  '流式输出', '子智能体', '多智能体', '沙箱', '审批', '长期记忆', '会话', 'llama.cpp', 'Webpack', 'Vite', '首屏', '水合',
  '虚拟 DOM', '状态管理', '组件化', '响应式', '打包体积', '懒加载', '服务端渲染', '跨域', 'CORS', 'Cookie', 'Session', '鉴权',
  '认证', '单点登录', 'OAuth', 'JWT', 'CSRF', 'XSS', 'SQL 注入', '越权', '权限模型', 'RBAC', '密钥轮转', '脱敏',
  '技术债', '代码评审', '重构手法', '圈复杂度', '静态检查', '类型检查', '空指针', '边界条件', '防御式编程', '灰度发布', '金丝雀', '特性开关',
  '回滚预案', '变更窗口', '本机', '实装', 'Python', 'JavaScript', 'TypeScript', 'Rust', 'Go', 'Java', 'React', 'Vue',
  'Node', 'ONNX', 'WebAssembly', 'GitHub', 'IDEA', 'WebStorm', 'DataGrip', 'npm', 'pnpm', 'uv', 'Gradle', 'Maven',
  'CMake', 'Ninja', 'GCC', 'Clang', 'curl', 'htop', 'Xcode', 'Android Studio', 'Postman', 'Insomnia', 'Wireshark', 'Proxyman',
  'Charles', 'DBeaver', 'Navicat', 'RedisInsight', '热词',
]

/** Merge the built-in list with caller-supplied terms; later spellings win, order is kept. */
function mergeHotwords(extra: readonly string[]): string[] {
  const seen = new Map<string, string>()
  for (const term of [...BUILTIN_HOTWORDS, ...extra]) {
    const trimmed = term.trim()
    if (trimmed.length === 0) continue
    seen.set(trimmed.toLowerCase(), trimmed)
  }
  return [...seen.values()]
}

function hotwordsFor(descriptor: ProviderDescriptor, config: Config): readonly string[] | undefined {
  switch (descriptor.kind) {
    case 'onnx':
      return config.hotwordsEnabled && descriptor.model?.family !== undefined
        && config.hotwordsModels.includes(descriptor.model.family)
        ? mergeHotwords(config.hotwords)
        : []
    case 'gpu':
      return config.hotwordsEnabled ? mergeHotwords(config.hotwords) : []
    case 'mimo':
    case 'xasr':
      return undefined
  }
}

/** Ask the native engine for the disk-only preparation state of one provider. */
function inspectProvider(id: string, config: Config): Promise<LocalPreparationState> {
  return new Promise((resolvePromise, rejectPromise) => {
    let binary: string
    try {
      binary = resolveEngineBinary()
    } catch (error) {
      rejectPromise(error instanceof Error ? error : new Error(String(error)))
      return
    }
    execFile(binary, ['inspect', '--data-root', config.dataRoot, '--provider', id], {
      encoding: 'utf8', env: process.env, timeout: 30_000, windowsHide: true,
    }, (error, stdout, stderr) => {
      if (error !== null) {
        rejectPromise(new Error(stderr.trim() || error.message))
        return
      }
      try {
        resolvePromise(JSON.parse(stdout) as LocalPreparationState)
      } catch (parseError) {
        rejectPromise(parseError instanceof Error ? parseError : new Error(String(parseError)))
      }
    })
  })
}

/** One registered DSH provider whose inference runs in the shared native backend. */
export class EngineSpeechProvider implements SpeechPreparation {
  readonly info: SpeechProviderInfo
  readonly descriptor: ProviderDescriptor
  private readonly client: EngineClient
  private readonly listeners = new Set<() => void>()
  private state: SpeechPreparationState
  private availabilityError: string | undefined
  private recheckHandler: (() => Promise<void>) | undefined
  private live = false
  private disposed = false
  private lastLivePhase: string | undefined
  private readonly stopEvents: () => void

  constructor(
    private readonly ctx: Context,
    private readonly config: Config,
    resolved: ResolvedProvider,
    options: {
      readonly role?: 'plugin' | 'ime' | undefined
      readonly clientId?: string | undefined
      readonly onReady?: (() => void) | undefined
      readonly onStateChange?: (() => void) | undefined
    } = {},
  ) {
    this.descriptor = resolved.descriptor
    this.info = resolved.info
    this.state = { phase: 'unprepared', steps: initialSteps(resolved.descriptor) } as SpeechPreparationState
    this.client = new EngineClient({
      dataRoot: config.dataRoot,
      providerId: resolved.descriptor.id,
      role: options.role ?? 'plugin',
      clientId: options.clientId,
    })
    this.stopEvents = this.client.onEvent((event) => {
      if (event.event !== 'state') return
      const next = event.data
      if (typeof next !== 'object' || next === null || typeof (next as { phase?: unknown }).phase !== 'string') return
      this.state = next as SpeechPreparationState
      this.live = true
      const phase = (next as { phase: string }).phase
      if (phase === 'ready' && this.lastLivePhase !== 'ready') options.onReady?.()
      this.lastLivePhase = phase
      this.publish()
      options.onStateChange?.()
    })
    void this.refreshLocal()
  }

  /** Refresh the disk-only state through the engine when no backend has answered yet. */
  async refreshLocal(): Promise<void> {
    if (this.disposed) return
    if (this.live && this.state.phase === 'ready') return
    try {
      const local = await inspectProvider(this.descriptor.id, this.config)
      if (this.disposed || this.live) return
      this.state = local as unknown as SpeechPreparationState
      this.publish()
    } catch (error) {
      this.ctx.logger.debug?.(`speech-multi could not inspect ${this.descriptor.id}: ${String(error)}`)
    }
  }

  /** @returns the current preparation state, or the VRAM availability failure for this selection. */
  snapshot(): SpeechPreparationState {
    if (this.availabilityError !== undefined) return { phase: 'failed', message: this.availabilityError }
    return this.state
  }

  /** @param listener - invalidation callback. @returns its disposer. */
  subscribe(listener: () => void): () => void {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  /**
   * Mark this provider unusable after a failed GPU pre-check, or clear that state.
   * @param message - failure text, or undefined to clear.
   */
  setUnavailable(message: string | undefined): void {
    if (this.availabilityError === message) return
    this.availabilityError = message
    this.publish()
  }

  /** Register a callback invoked to re-check GPU VRAM availability before failing. */
  setRecheckHandler(handler: (() => Promise<void>) | undefined): void {
    this.recheckHandler = handler
  }

  private publish(): void {
    for (const listener of this.listeners) listener()
  }

  prepare(options: SpeechPreparationOptions = {}): void {
    if (options.downloadSource !== undefined) throw new Error('speech-multi download source is unavailable')
    if (this.availabilityError !== undefined) {
      if (this.recheckHandler !== undefined) {
        void this.recheckHandler().then(() => {
          if (!this.disposed && this.availabilityError === undefined) this.prepare(options)
        }).catch(() => undefined)
      }
      this.publish()
      return
    }
    const steps = this.state.steps ?? initialSteps(this.descriptor)
    this.state = {
      phase: 'loading',
      step: 'check',
      startedAt: Date.now(),
      steps: steps.map((step): SpeechPreparationStep => step.kind === 'check' ? { kind: step.kind, status: 'running', startedAt: Date.now() } : step),
    } as SpeechPreparationState
    this.publish()
    void this.client.prepare().then(async () => {
      const status = await this.client.status().catch(() => undefined)
      if (this.disposed || status === undefined) return
      if (typeof status.preparation === 'object' && status.preparation !== null
        && typeof (status.preparation as { phase?: unknown }).phase === 'string') {
        this.state = status.preparation as SpeechPreparationState
        this.live = true
        this.publish()
      }
    }).catch((error: unknown) => {
      if (this.disposed) return
      this.state = { phase: 'failed', message: error instanceof Error ? error.message : String(error) }
      this.publish()
    })
  }

  async cancel(): Promise<void> {
    if (this.disposed) return
    try {
      await this.client.cancel()
    } catch (error) {
      this.ctx.logger.warn(`speech-multi could not cancel ${this.descriptor.id} preparation: ${String(error)}`)
    }
  }

  async transcribe(input: SpeechInput, signal: AbortSignal): Promise<Transcript> {
    if (this.availabilityError !== undefined) await this.recheckHandler?.()
    if (this.availabilityError !== undefined) throw new Error(this.availabilityError)
    const hotwords = hotwordsFor(this.descriptor, this.config)
    const result = await this.client.transcribe({
      audio: input.audio,
      language: input.language,
      ...hotwords === undefined ? {} : { hotwords },
    }, signal)
    return {
      text: result.text,
      audioSeconds: result.audioSeconds,
      inferenceSeconds: result.inferenceSeconds,
    }
  }

  /** Ask the already-running backend to unload its model; never starts one. */
  async unloadExisting(): Promise<void> {
    await this.client.unloadExisting().catch(() => false)
  }

  /** Drop the active socket without disposing the adapter so idle backends can exit. */
  disconnect(): void {
    this.client.disconnect()
  }

  /** Disconnect from the backend without stopping it. */
  async dispose(): Promise<void> {
    this.disposed = true
    this.stopEvents()
    this.client.close()
    this.listeners.clear()
  }
}
