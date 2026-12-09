################################################################################
#
# readsb
#
################################################################################

READSB_VERSION = $(call qstrip,$(BR2_PACKAGE_READSB_VERSION))
READSB_SITE = $(call github,wiedehopf,readsb,$(READSB_VERSION))
READSB_LICENSE = GPL-2.0+
READSB_LICENSE_FILES = COPYING
READSB_DEPENDENCIES = host-pkgconf librtlsdr libusb zlib zstd

# The tarball has no git metadata, and -Werror breaks on newer compilers.
define READSB_FIX_MAKEFILE
	$(SED) 's/ -Werror / /g' $(@D)/Makefile
endef
READSB_POST_PATCH_HOOKS += READSB_FIX_MAKEFILE

define READSB_BUILD_CMDS
	$(TARGET_MAKE_ENV) $(MAKE) -C $(@D) \
		CC="$(TARGET_CC)" \
		RTLSDR=yes DISABLE_INTERACTIVE=yes \
		OPTIMIZE="$(TARGET_CFLAGS)" \
		readsb
endef

define READSB_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/readsb $(TARGET_DIR)/usr/bin/readsb
endef

$(eval $(generic-package))
