// Darwin's wait4 reports the reaped process' peak RSS in bytes.
// Nothing from the compiler, caller or benchmark driver contributes to CPU times.
#include <errno.h>
#include <spawn.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern char **environ;

static double ms(struct timeval t) { return t.tv_sec * 1000.0 + t.tv_usec / 1000.0; }

int main(int argc, char **argv) {
    if (argc < 2) return 64;
    pid_t pid;
    struct rusage usage;
    int status;
    uint64_t start = clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW);
    int error = posix_spawn(&pid, argv[1], NULL, NULL, argv + 1, environ);
    if (error) {
        fprintf(stderr, "posix_spawn: %s\n", strerror(error));
        return 1;
    }
    while (wait4(pid, &status, 0, &usage) == -1) {
        if (errno != EINTR) { perror("wait4"); return 1; }
    }
    double elapsed = (clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW) - start) / 1e6;
    if (!WIFEXITED(status)) return 128 + WTERMSIG(status);
    if (WEXITSTATUS(status)) return WEXITSTATUS(status);
    fprintf(stderr, "{\"userMs\":%.3f,\"sysMs\":%.3f,\"wallMs\":%.6f,\"rssBytes\":%ld}\n",
            ms(usage.ru_utime), ms(usage.ru_stime), elapsed, usage.ru_maxrss);
    return 0;
}
