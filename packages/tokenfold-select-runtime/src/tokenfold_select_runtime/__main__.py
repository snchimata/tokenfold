import sys
if __name__ == '__main__':
    if len(sys.argv)>1 and sys.argv[1]=='provision':
        from .provision import main
        main(sys.argv[2:])
    elif len(sys.argv)>1 and sys.argv[1]=='verify':
        import argparse
        from .integrity import verify_file
        parser = argparse.ArgumentParser(prog='python -m tokenfold_select_runtime verify')
        parser.add_argument('approval')
        try:
            verify_file(parser.parse_args(sys.argv[2:]).approval)
        except (OSError, ValueError, RecursionError):
            raise SystemExit('Select approval could not be verified.') from None
        print('Select approval pins verified; runtime not qualified.')
    elif sys.argv[1:]==['worker']:
        from .worker import main
        raise SystemExit(main())
    else:
        raise SystemExit('expected provision, verify or worker')
