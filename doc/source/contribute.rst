Contribute
==========

.. contents:: Topics

.. highlight:: bash

You may be interrested in contribute to MySecureShell project. We're going to see here how you can do this :-)

Which kind of contribution are accepted?
----------------------------------------

Any kind of contribution is welcome in fact :-). 

* If it's a bug or feature related, do not hesitate to use GitHub issues to inform us.
* You created a patch for MySecureShell? Please use GitHub Pull Request to provide it.
* You made a plugin for a third party application? Please inform us! And if you want we host it, do not hesitate to inform us.
* The documentation is not good enough and you want to enhance it? Please make the changes from the sources by using a Pull Request
* The documentation is not translated into your language? You can have a look to Transifex website and we will integrate it.
* We did not make the package for your favorite distribution? Create your own and inform us how to install it, we will add it to the documentation!

As you can see, we're open to any kind of contribution and hope you'll enjoy contributing.

.. _code_contribute:

What is the easiest solution to contribute code or doc?
-------------------------------------------------------

Use the Rust toolchain pinned in ``rust-toolchain.toml`` and run the checks
from the repository root::

    just check
    just integration
    just coverage

``just integration`` and ``just coverage`` build their Linux test images
using ``tests/linux/Dockerfile``. The root ``Dockerfile`` builds the production
image. See ``AGENTS.md`` for the compatibility and validation requirements.

How can I contribute to the documentation?
------------------------------------------

The documentation sources are in ``doc/source``. Install the dependencies from
``doc/requirements.txt`` and run ``make -C doc html`` to generate the site
in ``doc/build/html``.

Share your MySecureShell usage and knowledge
--------------------------------------------

If you like MySecureShell, do not hesitate to make blog posts, social sharing (Twitter, Google+, Facebook...) or participate with us to help users on GitHub issues.

.. note:: MySecureShell is available on Twitter with `@MySecureShell <https://twitter.com/mysecureshell>`_ username.

You can also help us on testing futures releases by participating to beta tests.
