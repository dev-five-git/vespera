//! The macros of a file that calls them nowhere: a job they write stands in the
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

macro_rules! named_job_of_another_file {
    ($counter:expr) => {
        #[allow(clippy::unused_async)]
        #[vespera::cron("* * * * * *")]
        pub async fn named_by_the_macro() {
            $counter.fetch_add(1, Ordering::SeqCst);
        }
    };
}
pub(crate) use named_job_of_another_file;
