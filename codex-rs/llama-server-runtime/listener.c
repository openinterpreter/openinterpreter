// Use the platform SDK structures directly. Only match a listening IPv4
// socket bound to the exact loopback endpoint and owned by our live child.
#include <stdint.h>
#ifdef __APPLE__
#include <arpa/inet.h>
#include <libproc.h>

int local_listener_owned(uint32_t pid, uint16_t port) {
    struct proc_fdinfo fds[1024];
    int bytes = proc_pidinfo(pid, PROC_PIDLISTFDS, 0, fds, sizeof(fds));
    if (bytes <= 0 || (size_t)bytes >= sizeof(fds)) return 0;
    for (size_t i = 0; i < (size_t)bytes / sizeof(*fds); ++i) {
        if (fds[i].proc_fdtype != PROX_FDTYPE_SOCKET) continue;
        struct socket_fdinfo socket;
        if (proc_pidfdinfo(pid, fds[i].proc_fd, PROC_PIDFDSOCKETINFO,
                           &socket, sizeof(socket)) != sizeof(socket)) continue;
        if (socket.psi.soi_family != AF_INET || socket.psi.soi_kind != SOCKINFO_TCP) continue;
        const struct tcp_sockinfo *tcp = &socket.psi.soi_proto.pri_tcp;
        if (tcp->tcpsi_state == TSI_S_LISTEN &&
            tcp->tcpsi_ini.insi_laddr.ina_46.i46a_addr4.s_addr == htonl(INADDR_LOOPBACK) &&
            tcp->tcpsi_ini.insi_lport == htons(port)) return 1;
    }
    return 0;
}
#elif defined(_WIN32)
#include <winsock2.h>
#include <iphlpapi.h>
#include <stdlib.h>

int local_listener_owned(uint32_t pid, uint16_t port) {
    DWORD size = 0;
    if (GetExtendedTcpTable(NULL, &size, FALSE, AF_INET, TCP_TABLE_OWNER_PID_LISTENER, 0)
        != ERROR_INSUFFICIENT_BUFFER) return 0;
    MIB_TCPTABLE_OWNER_PID *table = malloc(size);
    if (!table) return 0;
    int owned = 0;
    if (GetExtendedTcpTable(table, &size, FALSE, AF_INET, TCP_TABLE_OWNER_PID_LISTENER, 0)
        == NO_ERROR) {
        for (DWORD i = 0; i < table->dwNumEntries; ++i) {
            const MIB_TCPROW_OWNER_PID *row = &table->table[i];
            if (row->dwLocalAddr == htonl(INADDR_LOOPBACK) && row->dwLocalPort == htons(port)) {
                owned = row->dwOwningPid == pid;
                break;
            }
        }
    }
    free(table);
    return owned;
}
#endif
