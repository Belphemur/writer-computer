// What every surface that names a secret to the user says, once: the request card, the run
// approval card and the secret-entry window. The Rust side says the same to the model
// (`never_sees!`), and a test pins the two together.

/** The promise, in these words wherever a value is asked for or a secret is used. */
export const NEVER_SEES = "The agent never sees this value. Only Writer stores it.";
