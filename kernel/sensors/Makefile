# SPDX-License-Identifier: GPL-2.0-only
#
# Out-of-tree build of legion_control_sensors.ko, the read-only sensors module.
#
#   make                  build for the running kernel
#   make KVER=<release>   build for another installed kernel
#   make W=1              build with extra compiler warnings
#   make clean

ifneq ($(KERNELRELEASE),)
# Invoked by kbuild.
obj-m := legion_control_sensors.o

else
# Invoked directly: hand over to kbuild for the selected kernel.
KVER ?= $(shell uname -r)
KDIR ?= /lib/modules/$(KVER)/build

# Unless CC or LLVM is given, build with the same compiler binary as the
# kernel (Ubuntu uses x86_64-linux-gnu-gcc); avoids kbuild's mismatch warning.
KBUILD_OPTS :=
ifeq ($(origin CC)$(LLVM),default)
KERNEL_CC := $(shell sed -n 's/^CONFIG_CC_VERSION_TEXT="\([^ "]*\).*/\1/p' $(KDIR)/.config 2>/dev/null)
ifneq ($(KERNEL_CC),)
ifneq ($(shell command -v $(KERNEL_CC) 2>/dev/null),)
KBUILD_OPTS += CC=$(KERNEL_CC)
endif
endif
endif

.PHONY: all modules clean

all: modules

modules:
	$(MAKE) -C $(KDIR) M=$(CURDIR) $(KBUILD_OPTS) modules

clean:
	$(MAKE) -C $(KDIR) M=$(CURDIR) clean

endif
