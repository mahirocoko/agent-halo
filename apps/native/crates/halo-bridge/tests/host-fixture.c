#include <sys/wait.h>
#include <unistd.h>

static int run_hook(const char *bridge, const char *directory, const char *event) {
    int input[2];
    if (pipe(input) != 0) {
        return 1;
    }
    pid_t child = fork();
    if (child == 0) {
        close(input[1]);
        if (dup2(input[0], STDIN_FILENO) < 0) {
            _exit(1);
        }
        close(input[0]);
        execl(bridge, bridge, "hook", "codex", "--event", event, "--mod-dir", directory, (char *)0);
        _exit(1);
    }
    close(input[0]);
    if (child < 0) {
        close(input[1]);
        return 1;
    }
    static const char payload[] = "{\"session_id\":\"synthetic-host\"}";
    ssize_t written = write(input[1], payload, sizeof(payload) - 1);
    close(input[1]);
    int status;
    return waitpid(child, &status, 0) != child || !WIFEXITED(status) || WEXITSTATUS(status) != 0
        || written != sizeof(payload) - 1;
}

int main(int argc, char **argv) {
    if (argc != 3) {
        return 1;
    }
    return run_hook(argv[1], argv[2], "SessionStart") || run_hook(argv[1], argv[2], "UserPromptSubmit");
}
