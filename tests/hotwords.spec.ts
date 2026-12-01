import { describe, expect, it } from 'vitest'
import { BUILTIN_HOTWORDS, mergeHotwords, phrasesFor, promptFor, HOTWORD_CPU_PROMPT_TERMS } from '../src/hotwords.ts'

describe('mergeHotwords', () => {
  it('carries the built-in developer vocabulary', () => {
    expect(BUILTIN_HOTWORDS.length).toBeGreaterThan(100)
    expect(mergeHotwords()).toContain('Kubernetes')
    expect(mergeHotwords()).toContain('微调')
  })

  it('appends caller terms and drops blank ones', () => {
    const merged = mergeHotwords([' 飞书 ', '', '   '])
    expect(merged.at(-1)).toBe('飞书')
    expect(merged).not.toContain('')
  })

  it('lets a caller correct the spelling of a built-in term', () => {
    const merged = mergeHotwords(['MySQL'])
    expect(merged.filter((term) => term.toLowerCase() === 'mysql')).toEqual(['MySQL'])
  })
})

describe('promptFor', () => {
  it('joins with an enumeration comma so the model reads it as a list', () => {
    expect(promptFor(['commit', '索引'])).toBe('commit、索引')
  })

  it('is empty when there is nothing to add', () => {
    expect(promptFor([])).toBe('')
  })
})

describe('phrasesFor', () => {
  it('separates phrases with a slash, the sherpa convention', () => {
    expect(phrasesFor(['commit', 'merge'])).toBe('commit/merge')
  })

  it('drops a term that would break the separator', () => {
    expect(phrasesFor(['a/b', 'commit'])).toBe('commit')
  })
})

describe('built-in vocabulary', () => {
  it('holds the expanded engineering list', () => {
    expect(BUILTIN_HOTWORDS.length).toBeGreaterThanOrEqual(300)
  })

  it('has no duplicates, so the prompt does not repeat itself', () => {
    const seen = new Set<string>()
    const duplicated: string[] = []
    for (const term of BUILTIN_HOTWORDS) {
      const key = term.toLowerCase()
      if (seen.has(key)) duplicated.push(term)
      seen.add(key)
    }
    expect(duplicated).toEqual([])
  })

  it('stays inside what the CPU prompt budget can carry', () => {
    // Fun-ASR-Nano spends these on a fixed 1024-token export budget, so the list is joined into one
    // string there; this guards the size rather than a byte count.
    expect(BUILTIN_HOTWORDS.join('、').length).toBeLessThan(4096)
  })
})

describe('CPU prompt budget', () => {
  it('sends a hundred terms, which leaves room for the audio placeholders', () => {
    const terms = mergeHotwords([])
    expect(terms.length).toBeGreaterThan(HOTWORD_CPU_PROMPT_TERMS)
    const prompt = promptFor(terms)
    expect(prompt.split('、')).toHaveLength(HOTWORD_CPU_PROMPT_TERMS)
    // Past roughly 1100 characters the export drops the audio and returns an empty transcript.
    expect(prompt.length).toBeLessThan(700)
  })

  it('keeps the configured order, so the first terms are the ones that matter most', () => {
    const prompt = promptFor(['第一条', '第二条', '第三条'], 2)
    expect(prompt).toBe('第一条、第二条')
  })

  it('returns everything when the budget is generous', () => {
    expect(promptFor(['a', 'b'], 100)).toBe('a、b')
  })
})

describe('dictation command vocabulary', () => {
  it('puts the commands at the front, where a misheard one costs an action', () => {
    expect(BUILTIN_HOTWORDS[0]).toBe('执行')
    expect(BUILTIN_HOTWORDS.slice(0, 10)).toEqual([
      '执行', '确认', '取消', '继续', '停止', '重试', '推送', '提交', '回滚', '部署',
    ])
  })

  it('ends with the name of the feature itself', () => {
    expect(BUILTIN_HOTWORDS.at(-1)).toBe('热词')
  })

  it('carries the commands into the CPU prompt, which only takes the first hundred', () => {
    const prompt = promptFor(mergeHotwords([]))
    expect(prompt.startsWith('执行、确认、取消')).toBe(true)
  })
})

describe('developer tools group', () => {
  it('names the tools people say, and nothing they do not', () => {
    for (const tool of ['GitHub', 'IDEA', 'WebStorm', 'DataGrip', 'npm', 'pnpm', 'uv', 'Gradle', 'Maven',
      'CMake', 'Ninja', 'GCC', 'Clang', 'curl', 'htop', 'Xcode', 'Android Studio', 'Postman',
      'Insomnia', 'Wireshark', 'Proxyman', 'Charles', 'DBeaver', 'Navicat', 'RedisInsight']) {
      expect(BUILTIN_HOTWORDS).toContain(tool)
    }
    // Removed on request: the list keeps only terms the user wants biased.
    expect(BUILTIN_HOTWORDS).not.toContain('GitLab')
    expect(BUILTIN_HOTWORDS).not.toContain('VSCode')
  })

  it('ends the AI list with the runtime this plugin drives', () => {
    const index = BUILTIN_HOTWORDS.indexOf('llama.cpp')
    expect(index).toBeGreaterThan(BUILTIN_HOTWORDS.indexOf('转写'))
  })
})

describe('model vocabulary', () => {
  it('includes the word for a conversation and keeps the runtime last', () => {
    const index = BUILTIN_HOTWORDS.indexOf('会话')
    expect(index).toBeGreaterThan(BUILTIN_HOTWORDS.indexOf('转写'))
    expect(index).toBeLessThan(BUILTIN_HOTWORDS.indexOf('llama.cpp'))
  })
})

describe('agent vocabulary', () => {
  it('carries the words agent work is discussed with', () => {
    for (const term of ['Agent', 'subAgent', 'MCP', '工具调用', '函数调用', '工作流', '任务分解',
      '上下文管理', '结构化输出', '流式输出', '子智能体', '多智能体', '沙箱', '审批', '长期记忆']) {
      expect(BUILTIN_HOTWORDS).toContain(term)
    }
  })

  it('keeps the runtime last in the model group', () => {
    // The group runs from the assistant vocabulary to llama.cpp; the tool group follows it.
    const runtime = BUILTIN_HOTWORDS.indexOf('llama.cpp')
    expect(runtime).toBeGreaterThan(BUILTIN_HOTWORDS.indexOf('会话'))
    expect(runtime).toBeGreaterThan(BUILTIN_HOTWORDS.indexOf('Agent'))
    expect(runtime).toBeLessThan(BUILTIN_HOTWORDS.indexOf('GitHub'))
  })
})

describe('package vocabulary', () => {
  it('names the package itself, not just the act of packaging', () => {
    expect(BUILTIN_HOTWORDS).toContain('包名')
    expect(BUILTIN_HOTWORDS).toContain('打包')
  })
})

describe('package and environment vocabulary', () => {
  it('covers package management and scope', () => {
    expect(BUILTIN_HOTWORDS).toContain('包管理')
    expect(BUILTIN_HOTWORDS).toContain('作用域')
  })

  it('covers the words for this machine and putting something into use', () => {
    expect(BUILTIN_HOTWORDS).toContain('本机')
    expect(BUILTIN_HOTWORDS).toContain('实装')
  })
})

describe('iteration vocabulary', () => {
  it('names the act of walking a collection', () => {
    expect(BUILTIN_HOTWORDS).toContain('遍历')
  })
})
