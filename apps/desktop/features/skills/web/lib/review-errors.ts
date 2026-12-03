// A review command's error is a string. "This review is gone" (answered, expired, another vault's
// or chat's) carries one word, from `shared/skill-review-gone.json` (`REVIEW_GONE` in
// `rust/commands.rs` reads the same file); anything else is a failure the card shows with a Retry
// and never settles on.
import shared from "@shared/skill-review-gone.json";

export const REVIEW_GONE: string = shared.word;

export const isReviewGone = (e: unknown): boolean => String(e).includes(REVIEW_GONE);
