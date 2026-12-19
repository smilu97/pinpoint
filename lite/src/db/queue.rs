use super::*;
use tokio::sync::{mpsc, oneshot};

type Apply = Box<dyn FnOnce(&Transaction) -> Result<()> + Send>;
pub(super) struct Job {
    apply: Apply,
    done: oneshot::Sender<Result<()>>,
}

pub(super) fn start(writer: Arc<Mutex<Connection>>, limit: usize) -> Result<mpsc::Sender<Job>> {
    let (send, mut receive) = mpsc::channel(limit);
    std::thread::Builder::new()
        .name("lite-ingest".into())
        .spawn(move || {
            while let Some(first) = receive.blocking_recv() {
                let Ok(mut conn) = writer.lock() else { break };
                // Drain existing backlog without delaying an isolated RPC.
                let mut jobs = vec![first];
                while jobs.len() < limit {
                    let Ok(job) = receive.try_recv() else { break };
                    jobs.push(job);
                }
                if let Err(e) = commit(&mut conn, jobs) {
                    eprintln!("ingest commit: {e}");
                }
            }
        })?;
    Ok(send)
}

fn commit(conn: &mut Connection, jobs: Vec<Job>) -> Result<()> {
    let tx = conn.transaction()?;
    let mut accepted = Vec::with_capacity(jobs.len());
    for Job { apply, done } in jobs {
        tx.execute_batch("SAVEPOINT request")?;
        match apply(&tx) {
            Ok(()) => accepted.push(done),
            Err(e) => {
                tx.execute_batch("ROLLBACK TO request")?;
                let _ = done.send(Err(e));
            }
        }
        tx.execute_batch("RELEASE request")?;
    }
    flush_maps(&tx)?;
    tx.commit()?;
    for done in accepted {
        let _ = done.send(Ok(()));
    }
    Ok(())
}

impl Db {
    pub async fn ingest<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Transaction) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let slot = tokio::time::timeout(Duration::from_secs(2), self.queue.reserve()).await??;
        let (done, committed) = oneshot::channel();
        let (result, value) = oneshot::channel();
        slot.send(Job {
            apply: Box::new(move |tx| {
                let _ = result.send(f(tx)?);
                Ok(())
            }),
            done,
        });
        committed.await??;
        Ok(value.await?)
    }
}
