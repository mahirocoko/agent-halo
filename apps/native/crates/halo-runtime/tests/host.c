#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc != 4) {
        return 1;
    }
    int input[2];
    if (pipe(input) != 0) {
        return 2;
    }
    pid_t hook = fork();
    if (hook == 0) {
        close(input[1]);
        if (dup2(input[0], STDIN_FILENO) < 0) {
            _exit(3);
        }
        close(input[0]);
        execl(argv[1], argv[1], "hook", "codex", "--event", "UserPromptSubmit",
              "--mod-dir", argv[2], "--port", argv[3], (char *)0);
        _exit(4);
    }
    close(input[0]);
    static const char payload[] = "{\"session_id\":\"trusted-fixture\"}";
    ssize_t written = write(input[1], payload, sizeof(payload) - 1);
    close(input[1]);
    int status;
    if (hook < 0 || waitpid(hook, &status, 0) != hook || !WIFEXITED(status) ||
        WEXITSTATUS(status) != 0 || written != sizeof(payload) - 1) {
        return 5;
    }
    char byte;
    while (read(STDIN_FILENO, &byte, sizeof(byte)) > 0) {}
    return 0;
}
