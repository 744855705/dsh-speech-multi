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
export declare const HOTWORD_CPU_PROMPT_TERMS = 100;
/**
 * Most terms a configuration may hold.
 *
 * Measured on the pinned models: a real-term list of six hundred changed nothing, while a list of
 * nonsensical terms at two hundred and fifty destroyed the transcript, so the count is not what
 * costs quality. Four hundred leaves roughly four thousand tokens of the context free for the
 * transcript itself.
 */
export declare const HOTWORD_CONFIG_LIMIT = 400;
/** Terms worth biasing, grouped the way a person would look for them. */
export declare const BUILTIN_HOTWORDS: readonly string[];
/**
 * Merge the built-in list with caller-supplied terms.
 *
 * Duplicates are dropped case-insensitively and later entries win, so a caller can correct the
 * spelling of a built-in term without editing this file.
 * @param extra - additional terms, in any order.
 * @returns one term per line of text, with the caller's spelling kept.
 */
export declare function mergeHotwords(extra?: readonly string[]): string[];
/**
 * Build the prompt fragment Fun-ASR reads.
 *
 * The model takes a plain string, and a comma-separated list reads as a vocabulary hint rather
 * than as a sentence to transcribe.
 * @param terms - merged hotwords.
 * @returns the prompt fragment, empty when there is nothing to add.
 */
export declare function promptFor(terms: readonly string[], limit?: number): string;
/**
 * Build the biasing phrase list X-ASR reads.
 *
 * sherpa separates phrases with `/`, and with `modelingUnit: bpe` the phrases are ordinary words
 * rather than token sequences.
 * @param terms - merged hotwords.
 * @returns the phrase string, empty when there is nothing to add.
 */
export declare function phrasesFor(terms: readonly string[]): string;
