//! The macro of a file that calls it nowhere: a job it writes stands in the
//! module of the call.

macro_rules! job_of_another_file {
    ($name:ident, $counter:expr) => {
        #[allow(clippy::unused_async)]
        #[vespera::cron("* * * * * *")]
        pub async fn $name() {
            $counter.fetch_add(1, Ordering::SeqCst);
        }
    };
}
pub(crate) use job_of_another_file;
