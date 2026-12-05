/* rtg: runtest con verdugo de GRUPO, para el tribunal LTP en K OS.
 * Diferencias con el rt de libc-test:
 *  - el hijo se hace lider de grupo (setpgid), y el timeout mata a
 *    TODO el grupo con kill(-pid): arboles de procesos e hilos caen
 *    con su lider, no solo el primogenito.
 *  - tras el veredicto, un barrido final kill(-pid) fumiga cualquier
 *    huerfano que el examen dejara vivo (la leccion de fcntl34: once
 *    hilos girando a 60k syscalls/s degradaban el sistema entero). */
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <sys/wait.h>

static void handler(int s) { (void)s; }

int main(int argc, char *argv[])
{
	int timeoutsec = 5, timeout = 0, status, opt, pid;
	sigset_t set;

	while ((opt = getopt(argc, argv, "t:")) != -1) {
		if (opt == 't') timeoutsec = atoi(optarg);
		else { fprintf(stderr, "uso: rtg [-t seg] cmd...\n"); return 2; }
	}
	if (optind >= argc) { fprintf(stderr, "uso: rtg [-t seg] cmd...\n"); return 2; }
	argv += optind;

	sigemptyset(&set);
	sigaddset(&set, SIGCHLD);
	sigprocmask(SIG_BLOCK, &set, 0);
	signal(SIGCHLD, handler);

	pid = fork();
	if (pid == 0) {
		setpgid(0, 0);
		execv(argv[0], argv);
		fprintf(stderr, "rtg: exec %s: %s\n", argv[0], strerror(errno));
		_exit(127);
	}
	if (pid < 0) { fprintf(stderr, "rtg: fork: %s\n", strerror(errno)); return 2; }
	setpgid(pid, pid); /* la otra mitad de la carrera clasica */

	if (sigtimedwait(&set, 0, &(struct timespec){timeoutsec, 0}) == -1) {
		if (errno == EAGAIN) timeout = 1;
		kill(-pid, SIGKILL);
	}
	if (waitpid(pid, &status, 0) != pid) {
		fprintf(stderr, "rtg: waitpid: %s\n", strerror(errno));
		return 2;
	}
	kill(-pid, SIGKILL); /* fumigacion: nadie sobrevive a su examen */

	if (WIFEXITED(status)) {
		if (WEXITSTATUS(status) == 0) return 0;
		printf("FAIL %s [status %d]\n", argv[0], WEXITSTATUS(status));
	} else if (timeout) {
		printf("FAIL %s [timed out]\n", argv[0]);
	} else if (WIFSIGNALED(status)) {
		printf("FAIL %s [signal %d]\n", argv[0], WTERMSIG(status));
	} else {
		printf("FAIL %s [unknown]\n", argv[0]);
	}
	return 1;
}
