// This consumer deliberately unifies the SDK encryption feature. It must not
// compile the plaintext-only native session facade. This code is never run.
use soulsteads_chat_connector::{
    Error,
    matrix_native::{NativeMatrixSession, RestoreSession},
};

pub async fn restore(input: RestoreSession<'_>) -> Result<NativeMatrixSession, Error> {
    NativeMatrixSession::restore(input).await
}
