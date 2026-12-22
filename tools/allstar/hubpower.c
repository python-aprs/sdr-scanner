/* hubpower: switch a USB hub's port power with usbfs, like uhubctl -a.
 *   hubpower /dev/bus/usb/001/002 off|on|cycle [ports=all] [seconds=5]
 * A hub with ganged switching cuts power only when every port is off. */
#include <fcntl.h>
#include <sys/ioctl.h>
#include <linux/usbdevice_fs.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int fd, nports;

static int ctrl(int req_type, int req, int value, int index, void *data, int len) {
    struct usbdevfs_ctrltransfer t = {
        .bRequestType = req_type, .bRequest = req, .wValue = value,
        .wIndex = index, .wLength = len, .timeout = 1000, .data = data};
    return ioctl(fd, USBDEVFS_CONTROL, &t);
}

static void power(int port, int on) {
    /* class request to a port: SET_FEATURE 3 / CLEAR_FEATURE 1, PORT_POWER 8 */
    for (int p = 1; p <= nports; p++)
        if (!port || p == port)
            if (ctrl(0x23, on ? 3 : 1, 8, p, 0, 0) < 0) perror("port power");
}

static void status(void) {
    for (int p = 1; p <= nports; p++) {
        unsigned char s[4];
        if (ctrl(0xa3, 0, 0, p, s, 4) == 4)
            printf("port %d: %s%s\n", p, (s[1] & 1) ? "power" : "off",
                   (s[0] & 1) ? " connect" : "");
    }
}

int main(int argc, char **argv) {
    if (argc < 3) {
        fprintf(stderr, "usage: %s /dev/bus/usb/BBB/DDD status|off|on|cycle [port|0] [seconds]\n", argv[0]);
        return 2;
    }
    if ((fd = open(argv[1], O_RDWR)) < 0) { perror(argv[1]); return 1; }
    unsigned char d[9];
    /* GET_DESCRIPTOR, hub class descriptor 0x29 */
    if (ctrl(0xa0, 6, 0x2900, 0, d, sizeof d) < 3) { perror("hub descriptor"); return 1; }
    nports = d[2];
    int port = argc > 3 ? atoi(argv[3]) : 0;
    int secs = argc > 4 ? atoi(argv[4]) : 5;
    if (!strcmp(argv[2], "off") || !strcmp(argv[2], "cycle")) power(port, 0);
    if (!strcmp(argv[2], "cycle")) { usleep(300000); status(); sleep(secs); }
    if (!strcmp(argv[2], "on") || !strcmp(argv[2], "cycle")) power(port, 1);
    status();
    return 0;
}
