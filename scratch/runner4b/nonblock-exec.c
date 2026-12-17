/*
 * dsh-rs piece 4b harness helper: set O_NONBLOCK on given fds, then exec a
 * command. Used to make the runner's fd 1 carry O_NONBLOCK so the pipeFds
 * contract case (O_NONBLOCK cleared only on listed pipeFds) is observable.
 *
 * Usage: nonblock-exec <fd,fd,...> -- <cmd> [args...]
 */
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv) {
	if (argc < 4 || strcmp(argv[2], "--") != 0) {
		fprintf(stderr, "usage: nonblock-exec <fd,fd,...> -- <cmd> [args...]\n");
		return 2;
	}
	char *list = argv[1];
	char *copy = strdup(list);
	for (char *tok = strtok(copy, ","); tok != NULL; tok = strtok(NULL, ",")) {
		int fd = atoi(tok);
		int flags = fcntl(fd, F_GETFL, 0);
		if (flags == -1 || fcntl(fd, F_SETFL, flags | O_NONBLOCK) == -1) {
			perror("fcntl");
			return 1;
		}
	}
	free(copy);
	execvp(argv[3], &argv[3]);
	perror("execvp");
	return 127;
}