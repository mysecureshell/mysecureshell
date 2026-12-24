Introduction
============

.. _my-reference-label:

What is MySecureShell?
----------------------

.. include:: mysecureshell_description.rst

Why SFTP and not FTP?
---------------------

If you're wondering why you should take MySecureShell as an SFTP server instead of a classical FTP, there are several reasons:

#. You do not have to open some dedicated firewall ports for file transfers
#. You are using one of the most used and secure protocol (SSH)
#. You do not have to manage SSL certificates to guaranty the security
#. As easy to use as a classical FTP server
#. As many or more features that you can find on any classical FTP servers
#. Easy to install, configure, maintain and use

What are MySecureShell's SFTP new features to OpenSSH
-----------------------------------------------------

Is MySecureShell really add enhanced features to OpenSSH sftp? Yes! Here is a sample of features of what MySecureShell is able to give:

* Bandwidth control
* Only authorized files and folders can be shown
* Advanced logging information
* ACL can be made with IP/Usernam/Groups/VirtualHost/...
* Confined environments (chroot, which is also available in the latests version of OpenSSH)
* Restrict users to have sftp only (shell access is disabled by default)
* And more...

Which Operating Systems are compatible with MySecureShell?
----------------------------------------------------------

The Rust implementation runs on Linux with OpenSSH, ``openat2`` and PID file
descriptor support. See :doc:`installation_source` for the package build or
:doc:`quick_try_docker` for the container image.
