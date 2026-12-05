/* aga: la lupa del forense (cap. 43). Pide al kernel el volcado de la
 * tabla de agentes: slot, estado, líder y syscalls desde el último
 * vistazo. El contador delató a los huérfanos inmortales de fcntl34 —
 * once hilos girando a 60k syscalls/s contra el candado gigante. */
#include <unistd.h>
#include <sys/syscall.h>

int main(void)
{
	syscall(0x1032); /* AGENT_DUMP: imprime por la consola del kernel */
	return 0;
}
