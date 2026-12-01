/**
 * Domain vocabulary handed to the recognizers that accept it.
 *
 * Two families can use these, in different ways. Fun-ASR-Nano takes them as prompt text, so the
 * list costs context from its fixed 1024-token budget. X-ASR takes them as biasing phrases, which
 * only apply under `modified_beam_search`, and too many phrases make the decoder hear them where
 * nobody said them. The list is therefore deliberately short and made of terms that are actually
 * misheard: proper nouns, product names, and the English words that Chinese speakers mix in.
 *
 * Everything here is developer and AI vocabulary; a caller appends their own through
 * `hotwordsEnabled` plus `hotwords` in the plugin configuration.
 */
/**
 * Terms a CPU prompt may carry.
 *
 * Fun-ASR-Nano is exported with a fixed 1024-token budget shared with the audio placeholders, and it
 * degrades silently rather than refusing: once the prompt outgrows the budget the placeholders are
 * truncated away and the transcript comes back empty. A hundred terms occupy roughly five hundred
 * characters, leaving the other half of the budget for audio.
 */
export const HOTWORD_CPU_PROMPT_TERMS = 100;
/**
 * Most terms a configuration may hold.
 *
 * Measured on the pinned models: a real-term list of six hundred changed nothing, while a list of
 * nonsensical terms at two hundred and fifty destroyed the transcript, so the count is not what
 * costs quality. Four hundred leaves roughly four thousand tokens of the context free for the
 * transcript itself.
 */
export const HOTWORD_CONFIG_LIMIT = 400;
/** Terms worth biasing, grouped the way a person would look for them. */
export const BUILTIN_HOTWORDS = [
    // Dictation commands, first because a misheard one repeats the wrong action.
    '执行', '确认', '取消', '继续', '停止', '重试', '推送', '提交', '回滚', '部署',
    '编译', '构建', '运行', '测试', '检查', '修复', '修改', '删除', '添加', '更新',
    '生成', '总结', '汇报', '记录', '分析', '解释', '对比', '列出', '打开', '关闭',
    '重启', '安装', '卸载', '保存', '导出', '搜索', '查看', '优化', '重构', '完成',
    // Version control.
    'commit', 'merge', 'rebase', 'branch', 'stash', 'tag', 'diff', 'fork', 'cherry-pick', 'pull request',
    // Build and dependencies.
    '链接', '依赖', '快照', '缓存', '打包', '产物', '中间件', '版本号', '包名',
    '包管理', '作用域', '遍历',
    // Containers and deployment.
    'Docker', 'Kubernetes', 'Pod', '容器', '镜像', '编排', '灰度', '蓝绿部署', '集群', '节点', '网关', '负载均衡',
    // Data and storage.
    'Redis', 'PostgreSQL', 'MySQL', 'MongoDB', 'Kafka', '消息队列', '索引', '事务', '分库分表', '慢查询', '幂等', '主从',
    // AI and large models.
    '大模型', '推理', '训练', '微调', '量化', '蒸馏', '提示词', '上下文', '上下文窗口', '向量', '嵌入',
    '检索增强', '智能体', '幻觉', '对齐', '数据集', '显存', '吞吐', '延迟', '参数量', '注意力', '分词器',
    // Engineering practice.
    'benchmark', '单元测试', '集成测试', '压测', '回归', '埋点', '告警', '日志', '堆栈',
    '超时', '并发', '线程池', '死锁', '降级', '熔断',
    // Terms and tools.
    'CLI', 'API', 'SDK', 'JSON', 'YAML', 'HTTP', 'REST',
    'gRPC', 'WebSocket', '前端', '后端', '接口', '序列化',
    // 版本控制与协作.
    'worktree', 'reflog', 'force push', 'squash', 'cherry pick', 'code review',
    'PR', 'MR', '冲突解决', '预提交钩子', 'monorepo', '语义化版本',
    // 构建与依赖.
    '依赖注入', '循环依赖', '依赖树', '锁文件', '预编译', '增量构建',
    '构建缓存', '交叉编译', '静态链接', '动态链接', '符号表', '热更新',
    // Container platforms and orchestration.
    'containerd', 'Helm', 'Istio', 'Envoy', '服务网格', '边车',
    '命名空间', 'ConfigMap', 'Secret', '就绪探针', '存活探针', '滚动更新',
    '资源配额', '水平扩容', '垂直扩容', '污点', '亲和性', 'Operator',
    // Database internals.
    '执行计划', '联合索引', '覆盖索引', '回表', '聚簇索引', '事务隔离',
    '幻读', '间隙锁', '行锁', '表锁', '主从复制', '读写分离',
    '分片键', '连接池', '最大连接数', '慢日志', 'B+树', 'MVCC',
    'WAL', 'binlog', 'redolog', '数据倾斜',
    // Messaging.
    'RocketMQ', 'RabbitMQ', 'Pulsar', '生产者', '消费者', '分区',
    '副本', '消费位点', '消息积压', '死信队列', '重复消费', '顺序消息',
    '削峰填谷',
    // Caching and search.
    'Redis 集群', '哨兵', '缓存穿透', '缓存击穿', '缓存雪崩', '淘汰策略',
    '持久化', '倒排索引', 'Elasticsearch', '分词', '聚合查询', '一致性哈希',
    // 接口与协议.
    'RESTful', 'OpenAPI', '幂等性', '退避', '限流',
    '令牌桶', '漏桶', '滑动窗口', '长连接', '心跳', '握手',
    'TLS', 'mTLS', 'HTTP2', 'Protobuf', 'multipart', '回压',
    // Observability.
    '链路追踪', '调用链', 'Span', '采样率', '分位数', '长尾延迟',
    '毛刺', '抖动', '看板', '告警规则', '抑制', '值班',
    '复盘', '根因分析', 'Prometheus', 'Grafana', 'OpenTelemetry', '结构化日志',
    '日志级别',
    // Performance and stability.
    '上下文切换', '缺页', '内存碎片', '垃圾回收', 'GC 停顿', '协程',
    '无锁', '自旋锁', '乐观锁', '悲观锁', '崩溃', '内存泄漏',
    '句柄泄漏', '火焰图', '热点代码', '压测基线', '容量评估', '水位',
    '混沌工程',
    // AI and large models.
    '推理框架', '推理服务', '上下文长度', '提示词工程', '少样本', '零样本',
    '思维链', '温度参数', 'beam search', 'token', 'tokenizer', '嵌入模型',
    '向量数据库', 'RAG', 'rerank', 'LoRA', 'SFT', 'RLHF',
    'KV 缓存', '量化感知训练', '多模态', '语音识别', '转写',
    // Agent work: the words this vocabulary's own subject is discussed with.
    'Agent', 'subAgent', 'MCP', '工具调用', '函数调用', '工作流',
    '任务分解', '上下文管理', '结构化输出', '流式输出',
    '子智能体', '多智能体', '沙箱', '审批', '长期记忆',
    '会话', 'llama.cpp',
    // Frontend.
    'Webpack', 'Vite', '首屏', '水合', '虚拟 DOM', '状态管理',
    '组件化', '响应式', '打包体积', '懒加载', '服务端渲染', '跨域',
    'CORS', 'Cookie', 'Session',
    // Security.
    '鉴权', '认证', '单点登录', 'OAuth', 'JWT', 'CSRF',
    'XSS', 'SQL 注入', '越权', '权限模型', 'RBAC', '密钥轮转',
    '脱敏',
    // Engineering practice.
    '技术债', '代码评审', '重构手法', '圈复杂度', '静态检查', '类型检查',
    '空指针', '边界条件', '防御式编程', '灰度发布', '金丝雀', '特性开关',
    '回滚预案', '变更窗口', '本机', '实装',
    // Languages and frameworks.
    'Python', 'JavaScript', 'TypeScript', 'Rust', 'Go', 'Java', 'React', 'Vue', 'Node', 'ONNX', 'WebAssembly',
    // Developer tools, by the names people actually say.
    'GitHub', 'IDEA', 'WebStorm', 'DataGrip',
    'npm', 'pnpm', 'uv', 'Gradle', 'Maven', 'CMake', 'Ninja',
    'GCC', 'Clang', 'curl', 'htop',
    'Xcode', 'Android Studio',
    'Postman', 'Insomnia', 'Wireshark', 'Proxyman', 'Charles', 'DBeaver', 'Navicat', 'RedisInsight',
    // The name of this feature itself, which dictation keeps mangling.
    '热词',
];
/**
 * Merge the built-in list with caller-supplied terms.
 *
 * Duplicates are dropped case-insensitively and later entries win, so a caller can correct the
 * spelling of a built-in term without editing this file.
 * @param extra - additional terms, in any order.
 * @returns one term per line of text, with the caller's spelling kept.
 */
export function mergeHotwords(extra = []) {
    const seen = new Map();
    for (const term of [...BUILTIN_HOTWORDS, ...extra]) {
        const trimmed = term.trim();
        if (trimmed.length === 0)
            continue;
        seen.set(trimmed.toLowerCase(), trimmed);
    }
    return [...seen.values()];
}
/**
 * Build the prompt fragment Fun-ASR reads.
 *
 * The model takes a plain string, and a comma-separated list reads as a vocabulary hint rather
 * than as a sentence to transcribe.
 * @param terms - merged hotwords.
 * @returns the prompt fragment, empty when there is nothing to add.
 */
export function promptFor(terms, limit = HOTWORD_CPU_PROMPT_TERMS) {
    return terms.slice(0, limit).join('、');
}
/**
 * Build the biasing phrase list X-ASR reads.
 *
 * sherpa separates phrases with `/`, and with `modelingUnit: bpe` the phrases are ordinary words
 * rather than token sequences.
 * @param terms - merged hotwords.
 * @returns the phrase string, empty when there is nothing to add.
 */
export function phrasesFor(terms) {
    return terms.filter((term) => !term.includes('/')).join('/');
}
//# sourceMappingURL=hotwords.js.map