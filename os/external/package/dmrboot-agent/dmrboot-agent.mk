################################################################################
#
# dmrboot-agent (prebuilt from this repository)
#
################################################################################

DMRBOOT_AGENT_VERSION = local
DMRBOOT_AGENT_SITE_METHOD = local
DMRBOOT_AGENT_SITE = $(BR2_EXTERNAL_DMRBOOT_PATH)/package/dmrboot-agent
DMRBOOT_AGENT_LICENSE = see repository
DMRBOOT_AGENT_BINARY = $(call qstrip,$(BR2_PACKAGE_DMRBOOT_AGENT_BINARY))

define DMRBOOT_AGENT_INSTALL_TARGET_CMDS
	test -x "$(DMRBOOT_AGENT_BINARY)" || { echo "dmrboot-agent: build it first (os/build.sh does)"; exit 1; }
	$(INSTALL) -D -m 0755 "$(DMRBOOT_AGENT_BINARY)" $(TARGET_DIR)/usr/bin/dmrboot-agent
endef

$(eval $(generic-package))
