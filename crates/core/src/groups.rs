//! Equal changes of many Messages in one call ([`MailSource::apply_all`]): what the default does,
//! and what a source with group requests needs beside its request.

use crate::contract::source::{Action, Applied, MailSource};
use crate::contract::{Error, Result};

/// The next request of the Account would get this error too: no connection, a refused sign-in, a
/// blocked service, a keyring that gives no sign-in, or a server that asks to wait.
pub fn stops_account(error: &Error) -> bool {
    matches!(
        error,
        Error::Offline(_)
            | Error::Auth(_)
            | Error::Blocked { .. }
            | Error::Storage(_)
            | Error::Server {
                retry_after: Some(_),
                ..
            }
    )
}

/// One `apply` after the other. After an error that stops the Account it calls nothing more, and
/// the other actions get the same error.
pub async fn one_by_one<S: MailSource + ?Sized>(
    source: &S,
    actions: &[Action],
) -> Vec<Result<Applied>> {
    let mut results = Vec::with_capacity(actions.len());
    for action in actions {
        let result = source.apply(action).await;
        let stop = result.as_ref().err().filter(|e| stops_account(e)).cloned();
        results.push(result);
        if let Some(error) = stop {
            results.resize(actions.len(), Err(error));
            break;
        }
    }
    results
}

/// Finds the Messages that a server refuses, for a source whose request changes many Messages and
/// gets one answer. `send` sends one request for a part of the changes and gives one [`Applied`]
/// for each. A part that the server refuses for good goes again in two halves, until the refused
/// Message is alone: one of 1,000 costs about 20 more requests.
///
/// Any other error can be the server's or the connection's, so more requests do not help: this
/// part and all that is left get it.
pub async fn split<'a, T, F>(
    changes: &'a [T],
    mut send: impl FnMut(&'a [T]) -> F,
) -> Vec<Result<Applied>>
where
    F: Future<Output = Result<Vec<Applied>>>,
{
    let mut results = Vec::with_capacity(changes.len());
    // The parts that are left, the first one last.
    let mut parts = vec![changes];
    while let Some(part) = parts.pop() {
        if part.is_empty() {
            continue;
        }
        match send(part).await {
            Ok(applied) if applied.len() == part.len() => {
                results.extend(applied.into_iter().map(Ok));
            }
            Ok(applied) => {
                let message = format!("{} answers for {} changes", applied.len(), part.len());
                let retry_after = None;
                results.resize(
                    changes.len(),
                    Err(Error::Server {
                        message,
                        retry_after,
                    }),
                );
                break;
            }
            Err(error) if stops_account(&error) || matches!(error, Error::Server { .. }) => {
                results.resize(changes.len(), Err(error));
                break;
            }
            Err(error) if part.len() == 1 => results.push(Err(error)),
            Err(_) => {
                let (first, second) = part.split_at(part.len() / 2);
                parts.extend([second, first]);
            }
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use super::*;

    fn actions(n: usize) -> Vec<Action> {
        let trash = |n| Action::Trash {
            remote_id: format!("m{n}"),
        };
        (0..n).map(trash).collect()
    }

    /// A future that never waits.
    fn now<T>(future: impl Future<Output = T>) -> T {
        match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("the future waits"),
        }
    }

    /// The results of `n` actions, when a request with one of `bad` gets its error, and the number
    /// of requests.
    fn run(n: usize, bad: &[(usize, Error)]) -> (Vec<Result<Applied>>, usize) {
        let actions = actions(n);
        let mut requests = 0;
        let results = now(split(&actions, |part| {
            requests += 1;
            let error = bad.iter().find(|(at, _)| part.contains(&actions[*at]));
            std::future::ready(match error {
                Some((_, error)) => Err(error.clone()),
                None => Ok(vec![Applied::Unchanged; part.len()]),
            })
        }));
        (results, requests)
    }

    fn refused() -> Error {
        Error::Rejected("no such label".into())
    }

    #[test]
    fn a_refused_message_is_alone_in_the_end() {
        for bad in [0, 1, 499, 500, 999] {
            let (results, requests) = run(1000, &[(bad, refused())]);
            assert_eq!(results.len(), 1000);
            for (at, result) in results.iter().enumerate() {
                assert_eq!(result.is_err(), at == bad, "message {at}, {bad} is refused");
            }
            assert!(requests <= 21, "{requests} requests");
        }
        assert_eq!(run(1000, &[]).1, 1);
        assert_eq!(run(0, &[]), (Vec::new(), 0));
    }

    #[test]
    fn another_error_ends_it_for_all_that_is_left() {
        let offline = Error::Offline("connection lost".into());
        let failed = Error::Server {
            message: "internal error".into(),
            retry_after: None,
        };
        for error in [offline, failed] {
            // The whole, the first half and its first quarter have the refused one, and so on; the
            // half without an answer gets one request.
            let (results, requests) = run(8, &[(0, refused()), (4, error.clone())]);
            assert_eq!(results[0], Err(refused()));
            assert_eq!(results[1..4], vec![Ok(Applied::Unchanged); 3]);
            assert_eq!(results[4..], vec![Err(error.clone()); 4]);
            assert_eq!(requests, 7);
            assert_eq!(run(8, &[(4, error)]).1, 1);
        }
    }

    #[test]
    fn a_request_with_too_few_answers_is_an_error_of_the_server() {
        let actions = actions(4);
        let results = now(split(&actions, |_| {
            std::future::ready(Ok(vec![Applied::Gone]))
        }));
        assert_eq!(results.len(), 4);
        assert!(
            results
                .iter()
                .all(|r| matches!(r, Err(Error::Server { .. })))
        );
    }
}
