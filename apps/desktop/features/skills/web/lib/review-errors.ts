// A review command's error is a string. "This review is gone" (answered, expired, another vault's
// or chat's) carries one word, from `shared/skill-review-gone.json` (`review::SETTLED` in Rust
// reads the same file); a "Keep these changes?" card nobody answered in time carries its own word
// and settles to its own text; anything else is a failure the card shows with a Retry and never
// settles on.
import shared from "@shared/skill-review-gone.json";

export const REVIEW_GONE: string = shared.word;
/** What a "Keep these changes?" card nobody answered in time says, once settled. */
export const NOT_KEPT: string = shared.notKept;

export const isReviewGone = (e: unknown): boolean => String(e).includes(REVIEW_GONE);
export const isReviewNotKept = (e: unknown): boolean => String(e).includes(shared.notKeptWord);
