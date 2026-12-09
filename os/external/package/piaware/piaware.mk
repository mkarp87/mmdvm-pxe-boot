################################################################################
#
# piaware (Tcl scripts; tcllauncher replaced by a small tclsh wrapper)
#
################################################################################

PIAWARE_VERSION = 8480286b449e88d8446bc56068ef80eb2d8c8c82
PIAWARE_SITE = $(call github,flightaware,piaware,$(PIAWARE_VERSION))
PIAWARE_LICENSE = BSD-3-Clause
PIAWARE_LICENSE_FILES = LICENSE.txt
PIAWARE_DEPENDENCIES = host-openssl tcl tcllib tclx tcltls dump1090-fa python-mlat-client

PIAWARE_MKINDEX = $(BR2_EXTERNAL_DMRBOOT_PATH)/package/piaware/mkindex.sh

define PIAWARE_BUILD_CMDS
	$(TARGET_CC) $(TARGET_CFLAGS) $(TARGET_LDFLAGS) \
		-o $(@D)/package/helpers/droproot $(@D)/package/helpers/droproot.c
endef

define PIAWARE_INSTALL_TARGET_CMDS
	# Packages
	mkdir -p $(TARGET_DIR)/usr/lib/piaware_packages/ca $(TARGET_DIR)/usr/lib/piaware_packages/helpers
	cp $(@D)/package/*.tcl $(TARGET_DIR)/usr/lib/piaware_packages/
	cp $(@D)/package/ca/*.pem $(TARGET_DIR)/usr/lib/piaware_packages/ca/
	cd $(TARGET_DIR)/usr/lib/piaware_packages/ca && for f in *.pem; do \
		h=$$($(HOST_DIR)/bin/openssl x509 -hash -noout -in $$f 2>/dev/null) && ln -sf $$f $$h.0; done; true
	$(INSTALL) -m 0755 $(@D)/package/helpers/droproot $(@D)/package/helpers/restart-receiver \
		$(@D)/package/helpers/restart-network $(@D)/package/helpers/update-piaware-config \
		$(TARGET_DIR)/usr/lib/piaware_packages/helpers/
	$(PIAWARE_MKINDEX) $(TARGET_DIR)/usr/lib/piaware_packages
	mkdir -p $(TARGET_DIR)/usr/lib/fa_adept_codec
	cp $(@D)/package/fa_adept_codec/*.tcl $(@D)/package/fa_adept_codec/*.codec \
		$(TARGET_DIR)/usr/lib/fa_adept_codec/
	$(PIAWARE_MKINDEX) $(TARGET_DIR)/usr/lib/fa_adept_codec
	# Programs
	mkdir -p $(TARGET_DIR)/usr/lib/piaware/helpers $(TARGET_DIR)/usr/lib/piaware-status
	cp $(@D)/programs/piaware/*.tcl $(TARGET_DIR)/usr/lib/piaware/
	cp $(@D)/programs/piaware-status/*.tcl $(TARGET_DIR)/usr/lib/piaware-status/
	for p in piaware piaware-status; do \
		printf '#!/usr/bin/tclsh8.6\n# Replaces tcllauncher: runs /usr/lib/%s/main.tcl\nset ::launchdir /usr/lib/%s\nlappend auto_path /usr/lib/piaware_packages /usr/lib/fa_adept_codec\nsource [file join $$::launchdir main.tcl]\n' $$p $$p \
			> $(TARGET_DIR)/usr/bin/$$p; \
		chmod 0755 $(TARGET_DIR)/usr/bin/$$p; \
	done
endef

$(eval $(generic-package))
