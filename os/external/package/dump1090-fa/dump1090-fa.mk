################################################################################
#
# dump1090-fa (with faup1090 and the SkyAware pages)
#
################################################################################

DUMP1090_FA_VERSION = $(call qstrip,$(BR2_PACKAGE_DUMP1090_FA_VERSION))
DUMP1090_FA_SITE = $(call github,flightaware,dump1090,$(DUMP1090_FA_VERSION))
DUMP1090_FA_LICENSE = GPL-2.0+
DUMP1090_FA_LICENSE_FILES = COPYING LICENSE
DUMP1090_FA_DEPENDENCIES = host-pkgconf librtlsdr libusb ncurses

# -Werror breaks on newer compilers.
define DUMP1090_FA_FIX_MAKEFILE
	$(SED) 's/ -Werror / /' $(@D)/Makefile
endef
DUMP1090_FA_POST_PATCH_HOOKS += DUMP1090_FA_FIX_MAKEFILE

DUMP1090_FA_MAKE_OPTS = \
	CC="$(TARGET_CC)" CFLAGS="$(TARGET_CFLAGS)" LDFLAGS="$(TARGET_LDFLAGS)" \
	UNAME=Linux ARCH=aarch64 \
	RTLSDR=yes CPUFEATURES=no BLADERF=no HACKRF=no LIMESDR=no SOAPYSDR=no \
	DUMP1090_VERSION=$(DUMP1090_FA_VERSION)

define DUMP1090_FA_BUILD_CMDS
	$(TARGET_MAKE_ENV) $(MAKE) -C $(@D) $(DUMP1090_FA_MAKE_OPTS) dump1090 faup1090
endef

define DUMP1090_FA_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/dump1090 $(TARGET_DIR)/usr/bin/dump1090-fa
	$(INSTALL) -D -m 0755 $(@D)/faup1090 $(TARGET_DIR)/usr/lib/piaware/helpers/faup1090
	rm -rf $(TARGET_DIR)/usr/share/skyaware
	mkdir -p $(TARGET_DIR)/usr/share/skyaware
	cp -a $(@D)/public_html/. $(TARGET_DIR)/usr/share/skyaware/
	rm -rf $(TARGET_DIR)/usr/share/skyaware/test
	ln -sfn /run/dmrboot/dump1090-fa $(TARGET_DIR)/usr/share/skyaware/data
endef

$(eval $(generic-package))
