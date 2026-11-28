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
